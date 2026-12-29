// The zustand store instance, its actions, and session release/claim.

import { create } from "zustand"
import { acpGetPromptOriginal, getFolderConversation } from "@/lib/api"
import {
  getConversationTranscript,
  getConversationTranscriptItems,
  getConversationTranscriptPage,
} from "@/lib/api/history-transcript"
import { getTranscriptItems, getTranscriptPage } from "@/lib/api/transcript"
import {
  TRANSCRIPT_PAGE_TURNS,
  type Item,
  type ItemId,
  type OlderCursor,
  type TranscriptItems,
} from "@/lib/agent-contract"
import { isNotFoundError, toErrorMessage } from "@/lib/app-error"
import type { CallOptions } from "@/lib/transport/types"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"
import {
  TAIL_TURNS_DEFAULT,
  type ConversationRuntimeSession,
  type ConversationRuntimeState,
  type ConversationRuntimeStore,
  type LoadOutcome,
  type PromptRewriteRecord,
  type RuntimeActions,
} from "@/stores/conversation-runtime/shape"
import {
  applyAgentEvent,
  applyAgentEvents,
  keepOlderTurns,
  knowsSeveralAgents,
  prependPage,
  replaceItems,
  transcriptFromSnapshot,
  type ClientTranscript,
} from "@/stores/conversation-runtime/transcript"
import {
  bumpGeneration,
  clearGenerations,
  fetchGeneration,
  historyIsLoading,
  historyLoads,
  isLatestGeneration,
  itemRequests,
  olderPageRequests,
  sessionHoldsActiveTurns,
  transcriptFailureOf,
  transcriptGeneration,
} from "@/stores/conversation-runtime/requests"
import {
  sameInstanceIds,
  withPromptMarks,
  withRewrittenUserTurn,
} from "@/stores/conversation-runtime/user-turns"
import {
  clearTimelineViews,
  optimisticItemOf,
} from "@/stores/conversation-runtime/timeline-view"

// ─── The live side ───────────────────────────────────────────────────────

/**
 * What the store needs from the event intake (`contexts/acp/intake.ts`),
 * which owns the live connections' snapshots and envelopes. Registered by the
 * connections provider; with none registered every conversation reads as
 * history.
 */
export interface LiveTranscriptDriver {
  /** The live connection the conversation follows, if any. */
  connectionOf(conversationId: number): string | null
  /** Load the connection's snapshot again (replaying what arrived meanwhile).
   *  Resolves with why it could not be loaded, `"cancelled"` if the connection
   *  ended before it was, `null` once it is shown. */
  reload(connectionId: string): Promise<{ error: unknown } | "cancelled" | null>
}

let liveDriver: LiveTranscriptDriver | null = null

export function setLiveTranscriptDriver(
  driver: LiveTranscriptDriver | null
): void {
  liveDriver = driver
}

// ─── Session helpers ─────────────────────────────────────────────────────

function createEmptySession(
  conversationId: number
): ConversationRuntimeSession {
  return {
    conversationId,
    externalId: null,
    dbConversationId: null,
    detail: null,
    detailLoading: false,
    detailError: null,
    acpLoadError: null,
    transcript: null,
    transcriptLoading: false,
    transcriptError: null,
    loadingOlderTurns: false,
    olderTurnsPrependEpoch: 0,
    optimisticTurns: [],
    syncState: "idle",
    activeTurnToken: null,
    sessionStats: null,
    pendingCleanup: false,
  }
}

/** The DB row a session's reads go to: its bound row, else its own key when
 *  that is a real id (a draft's virtual key has no row yet). */
function rowIdOf(
  session: ConversationRuntimeSession | undefined,
  conversationId: number
): number | null {
  if (session?.dbConversationId != null) return session.dbConversationId
  return conversationId > 0 ? conversationId : null
}

/**
 * `session` showing `transcript`, without the optimistic prompts it now holds:
 * a prompt is delivered once the transcript has a `user_message` whose
 * `op_id` is the id the prompt was sent under. Same object when nothing
 * changes.
 */
function withTranscript(
  session: ConversationRuntimeSession,
  transcript: ClientTranscript
): ConversationRuntimeSession {
  let optimisticTurns = session.optimisticTurns
  if (optimisticTurns.length > 0) {
    const delivered = deliveredOpIds(transcript, optimisticTurns)
    if (delivered.size > 0) {
      optimisticTurns = optimisticTurns.filter((t) => !delivered.has(t.id))
    }
  }
  if (
    session.transcript === transcript &&
    optimisticTurns === session.optimisticTurns &&
    !session.transcriptLoading &&
    session.transcriptError === null
  ) {
    return session
  }
  const next: ConversationRuntimeSession = {
    ...session,
    transcript,
    transcriptLoading: false,
    transcriptError: null,
  }
  if (knowsSeveralAgents(session)) next.severalAgents = true
  if (optimisticTurns !== session.optimisticTurns) {
    next.optimisticTurns = optimisticTurns
    if (optimisticTurns.length === 0) next.syncState = "idle"
  }
  return next
}

/** The ids among `pending` that a `user_message` of `t` carries as its
 *  `op_id`. */
function deliveredOpIds(
  t: ClientTranscript,
  pending: readonly { id: string }[]
): Set<string> {
  const wanted = new Set(pending.map((turn) => turn.id))
  const found = new Set<string>()
  for (let i = t.items.length - 1; i >= 0 && found.size < wanted.size; i--) {
    const item = t.items[i]
    if (item.type !== "user_message" || item.op_id === undefined) continue
    if (wanted.has(item.op_id)) found.add(item.op_id)
  }
  return found
}

/** What the first ask for a conversation waits, with nothing arriving. The
 *  backend may have a long session file to read. */
const LOAD_TIMEOUT_MS = 30_000

/** How a conversation is loaded: a lost answer is asked for again, so a load
 *  fails only by the backend's word. */
function untilAnswered(signal: AbortSignal): CallOptions {
  return { untilAnswered: true, timeoutMs: LOAD_TIMEOUT_MS, signal }
}

/** Reads of one item before giving up on it while it keeps moving. */
const MAX_ITEM_READS = 3

function revOf(t: ClientTranscript, itemId: ItemId): number {
  return t.revs.get(itemId)?.rev ?? 0
}

function sameCursor(a: OlderCursor | null, b: OlderCursor | null): boolean {
  if (a === null || b === null) return a === b
  return a.before === b.before && a.prefix_hash === b.prefix_hash
}

// ─── The store ───────────────────────────────────────────────────────────

export const useConversationRuntimeStore = create<ConversationRuntimeStore>()((
  set,
  get
) => {
  const sessionOf = (conversationId: number) =>
    get().byConversationId.get(conversationId)

  /**
   * Replace the session with `updater(session)`. `materialize` creates a
   * missing session first; without it a missing session is left alone. An
   * updater returning its argument changes nothing.
   */
  const update = (
    conversationId: number,
    updater: (
      session: ConversationRuntimeSession
    ) => ConversationRuntimeSession,
    materialize = true
  ): void => {
    set((state) => {
      const current = state.byConversationId.get(conversationId)
      if (!current && !materialize) return state
      const base = current ?? createEmptySession(conversationId)
      const next = updater(base)
      if (next === current) return state
      const byConversationId = new Map(state.byConversationId)
      byConversationId.set(conversationId, next)
      return { byConversationId }
    })
  }

  // ── Conversation row ──

  const loadRow = (conversationId: number): Promise<LoadOutcome> => {
    const rowId = rowIdOf(sessionOf(conversationId), conversationId)
    if (rowId === null) return Promise.resolve(null)
    const generation = bumpGeneration(fetchGeneration, conversationId)
    update(conversationId, (s) => ({
      ...s,
      detailLoading: true,
      detailError: null,
    }))
    // The transcript has what the agent said; opening the conversation waits
    // for the rest.
    return getFolderConversation(
      rowId,
      { tailTurns: TAIL_TURNS_DEFAULT, withoutReplies: true },
      untilAnswered(generation.signal)
    )
      .then((detail): LoadOutcome => {
        if (!isLatestGeneration(fetchGeneration, conversationId, generation)) {
          return "cancelled"
        }
        const externalId = detail.summary.external_id ?? null
        set((state) => {
          const current =
            state.byConversationId.get(conversationId) ??
            createEmptySession(conversationId)
          const nextExternalId = externalId ?? current.externalId
          const byConversationId = new Map(state.byConversationId)
          byConversationId.set(conversationId, {
            ...current,
            detail,
            detailLoading: false,
            detailError: null,
            externalId: nextExternalId,
            sessionStats: detail.session_stats ?? current.sessionStats,
          })
          if (nextExternalId === current.externalId) {
            return { byConversationId }
          }
          return {
            byConversationId,
            conversationIdByExternalId: reindexExternalId(
              state.conversationIdByExternalId,
              current.externalId,
              nextExternalId,
              conversationId
            ),
          }
        })
        return null
      })
      .catch((error: unknown): LoadOutcome => {
        if (!isLatestGeneration(fetchGeneration, conversationId, generation)) {
          return "cancelled"
        }
        const message = toErrorMessage(error)
        update(conversationId, (s) => ({
          ...s,
          detailLoading: false,
          // A row read before is still good to go on with.
          detailError: s.detail ? null : message,
        }))
        return { unsupported: false, message }
      })
  }

  // ── Transcript ──

  /**
   * A new transcript replaces the conversation's (a live snapshot shown, a
   * history load started): bump its generation, so loads and an older page
   * still out for the old one land nowhere, and settle that page here — its
   * stale answer returns without touching the session, so `loadingOlderTurns`
   * would otherwise stay set and keep paging off for good. A page asked for
   * from here on is a request of its own.
   */
  const supersedeTranscript = (conversationId: number): AbortController => {
    const generation = bumpGeneration(transcriptGeneration, conversationId)
    olderPageRequests.delete(conversationId)
    update(
      conversationId,
      (s) => (s.loadingOlderTurns ? { ...s, loadingOlderTurns: false } : s),
      false
    )
    return generation
  }

  const loadHistoryTranscript = async (
    conversationId: number
  ): Promise<LoadOutcome> => {
    const rowId = rowIdOf(sessionOf(conversationId), conversationId)
    if (rowId === null) return null
    const generation = supersedeTranscript(conversationId)
    historyLoads.set(conversationId, generation)
    update(conversationId, (s) =>
      s.transcriptLoading && s.transcriptError === null
        ? s
        : { ...s, transcriptLoading: true, transcriptError: null }
    )
    try {
      const snapshot = await getConversationTranscript(
        rowId,
        untilAnswered(generation.signal)
      )
      if (
        !isLatestGeneration(transcriptGeneration, conversationId, generation)
      ) {
        return "cancelled"
      }
      // A live connection's transcript stays. While its snapshot is still on
      // the way, the history is there to read.
      const shown = sessionOf(conversationId)?.transcript ?? null
      const live = liveDriver?.connectionOf(conversationId) ?? null
      const next =
        shown !== null && live !== null && shown.connectionId === live
          ? shown
          : keepOlderTurns(transcriptFromSnapshot(snapshot, null), shown)
      update(conversationId, (s) => withTranscript(s, next), false)
      return null
    } catch (error) {
      if (
        !isLatestGeneration(transcriptGeneration, conversationId, generation)
      ) {
        return "cancelled"
      }
      const failure = transcriptFailureOf(error)
      update(
        conversationId,
        (s) => ({
          ...s,
          transcriptLoading: false,
          transcriptError: failure,
        }),
        false
      )
      return failure
    } finally {
      if (historyLoads.get(conversationId) === generation) {
        historyLoads.delete(conversationId)
      }
    }
  }

  const loadLiveTranscript = async (
    conversationId: number,
    driver: LiveTranscriptDriver,
    connectionId: string
  ): Promise<LoadOutcome> => {
    update(conversationId, (s) =>
      s.transcript || s.transcriptLoading
        ? s
        : { ...s, transcriptLoading: true }
    )
    const outcome = await driver.reload(connectionId)
    // Still set where the connection ended before its snapshot came.
    if (!historyIsLoading(conversationId)) {
      update(
        conversationId,
        (s) => (s.transcriptLoading ? { ...s, transcriptLoading: false } : s),
        false
      )
    }
    if (outcome === null || outcome === "cancelled") return outcome
    return transcriptFailureOf(outcome.error)
  }

  const loadTranscript = (conversationId: number): Promise<LoadOutcome> => {
    const driver = liveDriver
    const connectionId = driver?.connectionOf(conversationId) ?? null
    if (driver && connectionId !== null) {
      return loadLiveTranscript(conversationId, driver, connectionId)
    }
    return loadHistoryTranscript(conversationId)
  }

  const setTranscript = (
    conversationId: number,
    transcript: ClientTranscript
  ): void => {
    // Supersedes a history load, and an older page, still out.
    supersedeTranscript(conversationId)
    update(conversationId, (s) =>
      withTranscript(s, keepOlderTurns(transcript, s.transcript))
    )
  }

  const liveTranscriptFailed = (
    conversationId: number,
    error: unknown
  ): void => {
    // The history may still come: its answer decides.
    if (historyIsLoading(conversationId)) return
    const failure = transcriptFailureOf(error)
    update(
      conversationId,
      (s) => {
        if (s.transcript) return s
        // A draft has no messages to miss, but on a host that is too old
        // none of its replies will show either.
        if (!failure.unsupported && rowIdOf(s, conversationId) === null) {
          return s
        }
        return { ...s, transcriptLoading: false, transcriptError: failure }
      },
      failure.unsupported
    )
  }

  const applyEvents: RuntimeActions["applyAgentEvents"] = (
    conversationId,
    connectionId,
    batch
  ) => {
    const before = sessionOf(conversationId)?.transcript ?? null
    if (!before || before.connectionId !== connectionId) return
    const next = applyAgentEvents(before, batch)
    if (next === before) return
    update(conversationId, (s) => withTranscript(s, next), false)
    // A delta out of step: read the item whole again.
    if (next.resync !== before.resync) {
      const flagged = [...next.resync].filter((id) => !before.resync.has(id))
      if (flagged.length > 0) void expandItems(conversationId, flagged)
    }
  }

  /**
   * Read the page before the loaded turns (`limit` turns, or as many as a first
   * load has) and prepend it. Single-flight; resolves whether a page was
   * prepended. A failure — a stale cursor among others — reloads the
   * transcript.
   *
   * The answer counts only while it is still this request's: not after the
   * session was removed or reset (which forget the request), and not after
   * another transcript replaced the one it was asked for (a newer generation)
   * or a page moved its cursor. Otherwise it changes nothing — no prepend, no
   * `loadingOlderTurns` cleared on someone else's behalf, and no reload that
   * would bring a removed session back.
   */
  const requestOlderPage = (
    conversationId: number,
    limit?: number
  ): Promise<boolean> => {
    const inFlight = olderPageRequests.get(conversationId)
    if (inFlight) return inFlight
    const session = sessionOf(conversationId)
    const t = session?.transcript ?? null
    const cursor = t?.older ?? null
    if (!session || !t || !cursor) return Promise.resolve(false)
    const connectionId = t.connectionId
    const rowId = rowIdOf(session, conversationId)
    let read: ReturnType<typeof getTranscriptPage>
    if (connectionId !== null) {
      read = getTranscriptPage(connectionId, cursor, limit)
    } else if (rowId !== null) {
      read = getConversationTranscriptPage(rowId, cursor, limit)
    } else {
      return Promise.resolve(false)
    }
    const generation = transcriptGeneration.get(conversationId)
    update(conversationId, (s) => ({ ...s, loadingOlderTurns: true }), false)
    /** Still this request's to settle. */
    const current = () =>
      olderPageRequests.get(conversationId) === request &&
      transcriptGeneration.get(conversationId) === generation
    const done = () =>
      update(
        conversationId,
        (s) => (s.loadingOlderTurns ? { ...s, loadingOlderTurns: false } : s),
        false
      )
    const request: Promise<boolean> = read
      .then((page) => {
        if (!current()) return false
        const latest = sessionOf(conversationId)?.transcript ?? null
        if (
          !latest ||
          latest.connectionId !== connectionId ||
          !sameCursor(latest.older, cursor)
        ) {
          done()
          return false
        }
        const next = prependPage(latest, page)
        const grew =
          next.items.length !== latest.items.length ||
          next.turns.length !== latest.turns.length
        update(
          conversationId,
          (s) => ({
            ...s,
            transcript: next,
            loadingOlderTurns: false,
            olderTurnsPrependEpoch: grew
              ? s.olderTurnsPrependEpoch + 1
              : s.olderTurnsPrependEpoch,
          }),
          false
        )
        return grew
      })
      .catch(async (error: unknown) => {
        if (!current()) return false
        // The turns before the window changed under the cursor (or the read
        // failed): start again from a fresh snapshot.
        console.warn("[ConversationRuntime] older page:", toErrorMessage(error))
        done()
        olderPageRequests.delete(conversationId)
        await loadTranscript(conversationId)
        return false
      })
      .finally(() => {
        if (olderPageRequests.get(conversationId) === request) {
          olderPageRequests.delete(conversationId)
        }
      })
    olderPageRequests.set(conversationId, request)
    return request
  }

  const loadOlderTurns = async (conversationId: number): Promise<void> => {
    await requestOlderPage(conversationId)
  }

  /**
   * Page turns in until the turn at `throughIndex` (counted from the
   * conversation's first turn) is loaded. Each page asks for everything down
   * to it, at least a normal page; a page already in flight is waited out.
   * Resolves whether it got there.
   */
  const loadOlderTurnsThrough = async (
    conversationId: number,
    throughIndex: number
  ): Promise<boolean> => {
    for (;;) {
      const t = sessionOf(conversationId)?.transcript ?? null
      if (!t) return false
      const before = t.older?.before ?? 0
      if (before <= throughIndex) return true
      const prepended = await requestOlderPage(
        conversationId,
        Math.max(TRANSCRIPT_PAGE_TURNS, before - throughIndex)
      )
      if (!prepended) return false
    }
  }

  /** Items of `t` whole, from where it was read. Once its connection has ended
   *  that is the conversation's history, which has them under the same ids. */
  const readItems = async (
    conversationId: number,
    t: ClientTranscript,
    itemIds: readonly ItemId[]
  ): Promise<TranscriptItems> => {
    const rowId = rowIdOf(sessionOf(conversationId), conversationId)
    if (t.connectionId !== null) {
      try {
        return await getTranscriptItems(t.connectionId, itemIds)
      } catch (error) {
        if (rowId === null || !isNotFoundError(error)) throw error
      }
    }
    return rowId === null ? {} : getConversationTranscriptItems(rowId, itemIds)
  }

  /**
   * Read `itemIds` whole (trimmed ones, or ones a delta found out of step), the
   * last of the transcript first, and put them in place: an answer has only so
   * many, and each is one update. What an answer has of an item is dropped when
   * the item changed meanwhile (its revision moved: a newer upsert or close
   * landed) or another transcript replaced the one it was asked for; it is read
   * again while the item still needs it (out of step, or still trimmed).
   */
  const expandItems = async (
    conversationId: number,
    itemIds: readonly ItemId[]
  ): Promise<void> => {
    const waiting = itemRequests.get(conversationId)
    if (waiting) {
      for (const id of itemIds) waiting.add(id)
      return
    }
    const wanted = new Set(itemIds)
    itemRequests.set(conversationId, wanted)
    const reads = new Map<ItemId, number>()
    try {
      // What else is drawn now asks in the same breath.
      await Promise.resolve()
      while (itemRequests.get(conversationId) === wanted) {
        const t = sessionOf(conversationId)?.transcript ?? null
        if (!t) return
        for (const id of wanted) {
          const needed = t.trimmed.has(id) || t.resync.has(id)
          if (!needed || (reads.get(id) ?? 0) >= MAX_ITEM_READS) {
            wanted.delete(id)
          }
        }
        if (wanted.size === 0) return
        const place = (id: ItemId) => t.index.get(id) ?? -1
        const asked = [...wanted].sort((a, b) => place(b) - place(a))
        const generation = transcriptGeneration.get(conversationId)
        const answer = await readItems(conversationId, t, asked)
        const items = answer.items ?? []
        const rest = new Set(answer.rest)
        const same = transcriptGeneration.get(conversationId) === generation
        const current = sessionOf(conversationId)?.transcript ?? null
        if (same && current) {
          const unmoved = items.filter(
            (item) => revOf(current, item.id) === revOf(t, item.id)
          )
          const next = replaceItems(current, unmoved)
          if (next !== current) {
            update(conversationId, (s) => withTranscript(s, next), false)
          }
        }
        const found = new Set(items.map((item) => item.id))
        for (const id of asked) {
          if (rest.has(id)) continue
          // In neither: it isn't there any more.
          if (same && !found.has(id)) wanted.delete(id)
          else reads.set(id, (reads.get(id) ?? 0) + 1)
        }
        if (rest.size === asked.length) return
      }
    } catch (error) {
      console.error(
        "[ConversationRuntime] expand items:",
        toErrorMessage(error)
      )
    } finally {
      if (itemRequests.get(conversationId) === wanted) {
        itemRequests.delete(conversationId)
      }
    }
  }

  // ── Prompts ──

  /** `${row id}:${send id}` of each original being asked for. */
  const promptOriginalRequests = new Set<string>()
  const loadPromptOriginal = async (
    conversationId: number,
    sendId: string
  ): Promise<void> => {
    const session = sessionOf(conversationId)
    if (!session) return
    if (session.promptRewrites?.get(sendId)?.original !== undefined) return
    const rowId = rowIdOf(session, conversationId)
    if (rowId == null) return
    const key = `${rowId}:${sendId}`
    if (promptOriginalRequests.has(key)) return
    promptOriginalRequests.add(key)
    try {
      const answer = await acpGetPromptOriginal(rowId, sendId)
      update(
        conversationId,
        (s) => {
          const known = s.promptRewrites?.get(sendId)
          // The live echo's extensions stand if the answer names none; with
          // no answer, a reloaded turn stays without extensions — and
          // without a mark.
          const extensions =
            answer && answer.extensions.length > 0
              ? answer.extensions
              : (known?.extensions ?? [])
          const original = answer ? answer.original : null
          if (
            known &&
            known.original === original &&
            sameInstanceIds(known.extensions, extensions)
          ) {
            return s
          }
          const rewrites = new Map<string, PromptRewriteRecord>(
            s.promptRewrites ?? []
          )
          rewrites.set(sendId, { extensions, original })
          return { ...s, promptRewrites: rewrites }
        },
        false
      )
    } catch (error) {
      console.error(
        "[ConversationRuntime] load prompt original:",
        toErrorMessage(error)
      )
    } finally {
      promptOriginalRequests.delete(key)
    }
  }

  const actions: RuntimeActions = {
    fetchDetail: (conversationId) => {
      const session = sessionOf(conversationId)
      if (!session?.transcript && !session?.transcriptLoading) {
        void loadTranscript(conversationId)
      }
      if (session?.detail || session?.detailLoading) return
      if (session && sessionHoldsActiveTurns(session)) return
      void loadRow(conversationId)
    },
    refetchDetail: async (conversationId) => {
      const [row, transcript] = await Promise.all([
        loadRow(conversationId),
        loadTranscript(conversationId),
      ])
      if (row !== null && row !== "cancelled") return row
      return transcript ?? row
    },
    loadTranscript,
    setTranscript,
    liveTranscriptFailed,
    applyAgentEvents: applyEvents,
    loadOlderTurns,
    loadOlderTurnsThrough,
    expandItems,
    appendOptimisticTurn: (conversationId, turn, turnToken) =>
      update(conversationId, (s) => ({
        ...s,
        optimisticTurns: [...s.optimisticTurns, turn],
        syncState: "awaiting_persist",
        activeTurnToken: turnToken,
      })),
    removeOptimisticTurn: (conversationId, id) =>
      update(
        conversationId,
        (s) => {
          const remaining = s.optimisticTurns.filter((t) => t.id !== id)
          if (remaining.length === s.optimisticTurns.length) return s
          return {
            ...s,
            optimisticTurns: remaining,
            // Back to idle once the last in-flight prompt is rolled back.
            syncState: remaining.length === 0 ? "idle" : s.syncState,
          }
        },
        false
      ),
    retractPrompt: (conversationId, opId) => {
      actions.removeOptimisticTurn(conversationId, opId)
      const t = sessionOf(conversationId)?.transcript
      const item = t?.items.find(
        (item) => item.type === "user_message" && item.op_id === opId
      )
      if (!t || !item) return
      const next = applyAgentEvent(
        t,
        { type: "item.close", item_id: item.id, status: "retracted" },
        t.seq
      )
      update(conversationId, (s) => withTranscript(s, next), false)
    },
    settleLeftOutPrompt: (conversationId, opId) =>
      update(
        conversationId,
        (s) => {
          const prompt = s.optimisticTurns.find((turn) => turn.id === opId)
          const turns = s.transcript?.turns ?? []
          const last = turns[turns.length - 1]
          if (!prompt || !last) return s
          const item: Item = {
            ...optimisticItemOf(prompt),
            status: "completed",
          }
          const leftOutPrompts = new Map(s.leftOutPrompts ?? [])
          leftOutPrompts.set(last.turn_id, item)
          const optimisticTurns = s.optimisticTurns.filter((t) => t !== prompt)
          return {
            ...s,
            leftOutPrompts,
            optimisticTurns,
            syncState: optimisticTurns.length === 0 ? "idle" : s.syncState,
          }
        },
        false
      ),
    truncateAtTurn: (conversationId, itemId) => {
      const t = sessionOf(conversationId)?.transcript ?? null
      if (!t || !t.index.has(itemId)) return false
      // The cut the coming `thread.truncate` makes, ahead of it; at the
      // transcript's own seq, so the intake's cursor is untouched.
      const next = applyAgentEvent(
        t,
        { type: "thread.truncate", item_id: itemId },
        t.seq
      )
      if (next !== t) {
        update(conversationId, (s) => withTranscript(s, next), false)
      }
      return true
    },
    notePromptMarks: (conversationId, messageId, marks, blocks) =>
      update(conversationId, (s) => {
        const marked = withPromptMarks(s, messageId, marks)
        if (!blocks?.length || !(marks.rewrite || marks.replacesCopy)) {
          return marked
        }
        return withRewrittenUserTurn(marked, messageId, blocks)
      }),
    loadPromptOriginal,
    noteSteerRewrite: (conversationId, noteId, rewrite) =>
      update(
        conversationId,
        (s) => {
          // The user message a steered note becomes is sent under the note
          // id (its `op_id`), like a prompt under its message id.
          const { send_id: sendId, extensions, original } = rewrite
          const known = s.promptRewrites?.get(sendId)
          if (
            s.promptSendIds?.get(noteId) === sendId &&
            known &&
            known.original === original &&
            sameInstanceIds(known.extensions, extensions)
          ) {
            return s
          }
          const sendIds = new Map<string, string>(s.promptSendIds ?? [])
          sendIds.set(noteId, sendId)
          const rewrites = new Map<string, PromptRewriteRecord>(
            s.promptRewrites ?? []
          )
          rewrites.set(sendId, { extensions, original })
          return { ...s, promptSendIds: sendIds, promptRewrites: rewrites }
        },
        false
      ),
    setExternalId: (conversationId, externalId) =>
      set((state) => {
        const current =
          state.byConversationId.get(conversationId) ??
          createEmptySession(conversationId)
        const byConversationId = new Map(state.byConversationId)
        byConversationId.set(conversationId, { ...current, externalId })
        return {
          byConversationId,
          conversationIdByExternalId: reindexExternalId(
            state.conversationIdByExternalId,
            current.externalId,
            externalId,
            conversationId
          ),
        }
      }),
    setDbConversationId: (conversationId, dbConversationId) =>
      update(conversationId, (s) =>
        s.dbConversationId === dbConversationId ? s : { ...s, dbConversationId }
      ),
    setSyncState: (conversationId, syncState) =>
      update(conversationId, (s) =>
        s.syncState === syncState ? s : { ...s, syncState }
      ),
    migrateConversation: (fromConversationId, toConversationId) => {
      if (fromConversationId === toConversationId) return
      bumpGeneration(fetchGeneration, fromConversationId)
      bumpGeneration(transcriptGeneration, fromConversationId)
      clearTimelineViews(fromConversationId)
      set((state) => {
        const from = state.byConversationId.get(fromConversationId)
        if (!from) return state
        const to =
          state.byConversationId.get(toConversationId) ??
          createEmptySession(toConversationId)
        // The draft's transcript follows the connection it sent on; the
        // target's (a history load, if any) gives way to it.
        const fromLeads = from.transcript !== null
        const merged: ConversationRuntimeSession = {
          ...to,
          ...from,
          conversationId: toConversationId,
          detail: to.detail ?? from.detail,
          detailLoading: to.detailLoading || from.detailLoading,
          detailError: to.detailError ?? from.detailError,
          transcript: fromLeads ? from.transcript : to.transcript,
          transcriptLoading: fromLeads
            ? from.transcriptLoading
            : to.transcriptLoading,
          transcriptError: fromLeads
            ? from.transcriptError
            : to.transcriptError,
          optimisticTurns: [...from.optimisticTurns, ...to.optimisticTurns],
          syncState: to.syncState !== "idle" ? to.syncState : from.syncState,
          activeTurnToken: to.activeTurnToken ?? from.activeTurnToken,
        }
        const byConversationId = new Map(state.byConversationId)
        byConversationId.delete(fromConversationId)
        byConversationId.set(toConversationId, merged)
        const conversationIdByExternalId = new Map(
          state.conversationIdByExternalId
        )
        for (const [externalId, id] of conversationIdByExternalId) {
          if (id === fromConversationId) {
            conversationIdByExternalId.set(externalId, toConversationId)
          }
        }
        if (merged.externalId) {
          conversationIdByExternalId.set(merged.externalId, toConversationId)
        }
        return { byConversationId, conversationIdByExternalId }
      })
    },
    setPendingCleanup: (conversationId, pendingCleanup) =>
      update(conversationId, (s) =>
        s.pendingCleanup === pendingCleanup ? s : { ...s, pendingCleanup }
      ),
    setAcpLoadError: (conversationId, error) =>
      update(conversationId, (s) =>
        s.acpLoadError === error ? s : { ...s, acpLoadError: error }
      ),
    removeConversation: (conversationId) => {
      // Still shown by a bound view (`holdRuntimeSession`): removed when the
      // last one lets go, not under it.
      if (sessionHolds.has(conversationId)) {
        removalsWhileHeld.add(conversationId)
        return
      }
      // Invalidate any outstanding load so a late answer can't resurrect the
      // session.
      bumpGeneration(fetchGeneration, conversationId)
      bumpGeneration(transcriptGeneration, conversationId)
      olderPageRequests.delete(conversationId)
      clearTimelineViews(conversationId)
      set((state) => {
        const current = state.byConversationId.get(conversationId)
        if (!current) return state
        const byConversationId = new Map(state.byConversationId)
        byConversationId.delete(conversationId)
        if (!current.externalId) return { byConversationId }
        const conversationIdByExternalId = new Map(
          state.conversationIdByExternalId
        )
        conversationIdByExternalId.delete(current.externalId)
        return { byConversationId, conversationIdByExternalId }
      })
    },
    reset: () => {
      olderPageRequests.clear()
      clearTimelineViews(null)
      set(emptyState())
    },
  }

  return {
    ...emptyState(),
    actions,
  }
})

function emptyState(): ConversationRuntimeState {
  return {
    byConversationId: new Map<number, ConversationRuntimeSession>(),
    conversationIdByExternalId: new Map<string, number>(),
  }
}

function reindexExternalId(
  index: Map<string, number>,
  previousExternalId: string | null,
  nextExternalId: string | null,
  conversationId: number
): Map<string, number> {
  const next = new Map(index)
  if (previousExternalId) next.delete(previousExternalId)
  if (nextExternalId) next.set(nextExternalId, conversationId)
  return next
}

// Sessions a view released on unmount, each waiting one task for its removal.
const pendingSessionReleases = new Map<number, ReturnType<typeof setTimeout>>()

/**
 * Remove a runtime session once the current task is over, unless a view claims
 * it first (`claimRuntimeSession`).
 *
 * This is how a conversation view gives up its session on unmount, because an
 * unmount cannot tell that a view is about to mount straight back onto the
 * same session: React StrictMode replays the effects of every fresh mount in
 * development, and the desktop/mobile layout swap remounts every view in one
 * commit. Neither moves the tab, so neither is a reparent, and removing the
 * session on the spot emptied the transcript under the view that came back.
 */
export function releaseRuntimeSession(conversationId: number): void {
  const pending = pendingSessionReleases.get(conversationId)
  if (pending != null) clearTimeout(pending)
  pendingSessionReleases.set(
    conversationId,
    setTimeout(() => {
      pendingSessionReleases.delete(conversationId)
      useConversationRuntimeStore
        .getState()
        .actions.removeConversation(conversationId)
    }, 0)
  )
}

/** Keep a session a view is mounting on: cancels its pending release. */
export function claimRuntimeSession(conversationId: number): void {
  const pending = pendingSessionReleases.get(conversationId)
  if (pending == null) return
  clearTimeout(pending)
  pendingSessionReleases.delete(conversationId)
}

// The holds on each session (`holdRuntimeSession`), and the sessions whose
// removal was asked for while held.
const sessionHolds = new Map<number, number>()
const removalsWhileHeld = new Set<number>()

/**
 * Keep a session in the store while its transcript is bound to a view (the
 * connections provider's `bindTranscriptView` takes one per binding): until
 * every hold is let go, `removeConversation` leaves it alone — the delegation
 * provider and a sub-agent dialog can show one conversation, and closing the
 * dialog must not drop it, or the events that follow, under the card.
 *
 * Returns this hold's release (idempotent). A removal asked for while held
 * happens once the last hold goes, a task later (`releaseRuntimeSession`), so
 * a view mounting straight back keeps it.
 */
export function holdRuntimeSession(conversationId: number): () => void {
  sessionHolds.set(conversationId, (sessionHolds.get(conversationId) ?? 0) + 1)
  claimRuntimeSession(conversationId)
  let released = false
  return () => {
    if (released) return
    released = true
    const left = (sessionHolds.get(conversationId) ?? 1) - 1
    if (left > 0) {
      sessionHolds.set(conversationId, left)
      return
    }
    sessionHolds.delete(conversationId)
    if (removalsWhileHeld.delete(conversationId)) {
      releaseRuntimeSession(conversationId)
    }
  }
}

/**
 * Reset store state + module-level caches to a clean slate. Used by tests, and
 * by the backend-scoped reset registry if a realm's backend identity ever
 * changes (an invariant-violating transition that does not occur today — see
 * `RemoteConnectionGate`). In normal operation the store lives for the window's
 * lifetime and is never reset.
 */
export function resetConversationRuntimeStore(): void {
  clearGenerations(fetchGeneration)
  clearGenerations(transcriptGeneration)
  historyLoads.clear()
  olderPageRequests.clear()
  itemRequests.clear()
  for (const pending of pendingSessionReleases.values()) clearTimeout(pending)
  pendingSessionReleases.clear()
  sessionHolds.clear()
  removalsWhileHeld.clear()
  clearTimelineViews(null)
  useConversationRuntimeStore.setState(emptyState())
}

// Reset this backend-scoped store on any (currently-unreachable) in-realm
// backend switch. See `backend-scoped-store-reset.ts`.
registerBackendScopedStoreReset(resetConversationRuntimeStore)
