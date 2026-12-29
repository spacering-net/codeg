"use client"

/**
 * State + actions for the live-feedback ("steering") side channel, lifted out of
 * the old always-on composer bar. The user opens a dialog (from the composer
 * "+" menu) and sends a short note to the running agent; it is delivered the next
 * time the agent calls the `check_user_feedback` MCP tool. Sent notes render as
 * read-only rows above the composer, flipping from "waiting" to "received" once
 * the agent reads them.
 *
 * Cooperative by design: the agent must call the tool to see a note, so this is
 * a side channel, not a hard interrupt. If the turn ends between opening the
 * dialog and sending, the note is rerouted through the message queue
 * (`onResendAsPrompt`) so it is never silently dropped.
 *
 * A note the agent never got round to reading survives the turn it was written
 * for: at turn end the list keeps the still-`pending` rows and flips to its
 * expired form, which says the agent finished without reading them and offers
 * to resend each one as an ordinary message (`resendNote`) or drop it
 * (`dismissNote`). Delivered rows retire with the turn — they did their job.
 * Notes are turn-scoped either way: the next `user_message` clears the lot.
 *
 * State is hydrated from the session snapshot on mount / connection change (so a
 * refresh or a second mid-turn viewer recovers pending notes) and then kept live
 * via the `feedback_submitted` / `feedback_consumed` event stream. Consumed-id
 * tombstones reconcile a consume event that races ahead of hydration.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useAcpEvent } from "@/contexts/acp-connections-context"
import {
  acpGetSessionSnapshot,
  exchangeSessionFeedbackHandle,
  submitSessionFeedback,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { heldPromptOf, PromptDeniedError } from "@/lib/extensions/acp-compat"
import { notify } from "@/lib/notify"
import { isNoActiveTurnRejection } from "@/lib/turn-busy"
import type {
  ConnectionStatus,
  FeedbackItem,
  PromptInputBlock,
  PromptReroute,
} from "@/lib/types"
import { randomUUID } from "@/lib/utils"

/** A note resent as an ordinary prompt of its own text: nothing is held for
 *  it (`handle: null`), the way every resend went before extensions. */
function plainResend(text: string): PromptReroute {
  return { handle: null, display: { text, blocks: [{ type: "text", text }] } }
}

const PROMPT_HANDLE_REJECTED_MARKER = "prompt handle rejected"

/** The backend's definitive "no handle for this note" (`PromptHandleRejected`:
 *  the note is gone or was consumed) — as opposed to a failure worth a retry. */
function isPromptHandleRejection(error: unknown): boolean {
  if (typeof error === "string") {
    return error.includes(PROMPT_HANDLE_REJECTED_MARKER)
  }
  if (error && typeof error === "object") {
    if ((error as { code?: unknown }).code === "prompt_handle_rejected") {
      return true
    }
    const message = (error as { message?: unknown }).message
    return (
      typeof message === "string" &&
      message.includes(PROMPT_HANDLE_REJECTED_MARKER)
    )
  }
  return false
}

type FeedbackSettlement =
  | { status: "delivered"; delivered_at: string }
  | { status: "failed"; delivery_error: string }

/** Merge snapshot-hydrated notes with live ones, keyed by id; live entries win
 *  (they carry the most recent status). Snapshot order first, live-only after. */
function mergeNotes(
  base: FeedbackItem[],
  live: FeedbackItem[]
): FeedbackItem[] {
  const byId = new Map<string, FeedbackItem>()
  for (const n of base) byId.set(n.id, n)
  for (const n of live) {
    const stored = byId.get(n.id)
    if (
      (stored?.status === "delivered" || stored?.status === "failed") &&
      (n.status === "pending" || n.status === "sent")
    )
      continue
    byId.set(n.id, n)
  }
  return [...byId.values()]
}

export interface UseSessionFeedbackArgs {
  connectionId: string | null
  connStatus: ConnectionStatus | null
  /** Whether the live-feedback feature is enabled (global setting). */
  enabled: boolean
  /**
   * Note ids the live transcript adopted as mid-turn user turns
   * (`ConnectionState.steeredMessageIds`). Their strips are dropped: the note
   * IS the message now, and showing both would print it twice.
   *
   * Taken from the connection rather than derived here on purpose. The
   * transcript can only adopt a note while a turn is actually running, and a
   * note submitted on the closing edge of one may miss that window; letting
   * this hook guess would eventually guess the other way from the reducer and
   * leave a message showing in neither place.
   */
  steeredMessageIds?: readonly string[]
  /** Reroute a note as an ordinary prompt when the turn ended before it could be
   *  submitted (turn-end race), or when the user resends an unread or failed
   *  one. With a `handle`, the backend holds the prompt (an extension admitted
   *  it; plan §7.3): queue the handle with `display`. With `handle: null`,
   *  queue `blocks` (the note's own draft, attachments included) or else
   *  `display.text` as an ordinary prompt, as before extensions. */
  onResendAsPrompt?: (
    resend: PromptReroute,
    blocks?: PromptInputBlock[]
  ) => void
  /** The "Experimental: Extensions" switch. While it is off a resend never
   *  asks the backend for a handle. */
  extensionsEnabled?: boolean
  /** A resend is trading its note for a handle (`true`) or is done (`false`).
   *  The host holds its queue's flush meanwhile: a turn starting would clear
   *  the note before the backend kept its original. Only while the exchange
   *  is in flight: a note whose exchange failed is an unread note again, and
   *  like every unread note it lasts until the next turn. */
  onResendExchange?: (pending: boolean) => void
}

export interface UseSessionFeedback {
  /** All notes for the current turn (pending + delivered). */
  notes: FeedbackItem[]
  /** Global feature flag — gates whether the "+" menu entry is shown at all. */
  featureEnabled: boolean
  /** Whether a note can be sent right now (entry is enabled vs. greyed out). */
  canSubmit: boolean
  /** Which channel a note would ride: `native` = the ACP `_session/steering`
   *  push (injected into the running turn immediately), `pull` = the
   *  `check_user_feedback` MCP tool (read when the agent next checks). Drives
   *  copy and the composer's mid-turn send entry. Backend-synthesized — never
   *  derived from agent type here. */
  channel: "native" | "pull"
  /** Whether THIS session has a working mid-turn delivery channel at all: a
   *  live connection plus native push or the pull tool. Gates the composer's
   *  mid-turn send affordance (`channel` picks its copy); a session with
   *  neither keeps the historical Stop-only prompting form. Distinct from
   *  `canSubmit`, which additionally folds in the feature flag and the
   *  prompting scope — the composer enforces that where the button renders. */
  steerAvailable: boolean
  /** Whether to render the notes list above the composer. */
  showList: boolean
  /** Whether the listed notes outlived their turn: the agent finished without
   *  reading them, so the list drops its "waiting" reading and switches to the
   *  expired form (say so, then offer {@link resendNote} / {@link dismissNote}).
   *  Only ever true for notes still `pending` — a delivered one has nothing
   *  left to salvage. */
  notesExpired: boolean
  /** Send an expired note's text as an ordinary message (via
   *  `onResendAsPrompt`) and retire its row. */
  resendNote: (id: string) => void
  /** Retire an expired note's row without sending it. */
  dismissNote: (id: string) => void
  /** Whether a submit is in flight (disables the dialog send button). */
  submitting: boolean
  dialogOpen: boolean
  openDialog: () => void
  closeDialog: () => void
  /** Send a note. Closes the dialog on success; one that came after the
   *  turn's end stays in it. */
  submit: (text: string) => Promise<void>
  /** Composer-facing raw submit: same optimistic note append on success, but
   *  every failure — including the turn-end `NoActiveTurn` race — is
   *  RETHROWN untouched (no toast, no reroute). The composer owns its own
   *  fallback and draft-preservation policy, which `submit`'s
   *  dialog-shaped error handling would preempt. `blocks` carries the full
   *  draft when it holds attachments (native wire only; the backend's
   *  `NoActiveTurn` rejection on the pull path reroutes it to the queue
   *  whole, so an attachment is never silently dropped); `text` stays the
   *  recorded/display form. */
  steer: (text: string, blocks?: PromptInputBlock[]) => Promise<FeedbackItem>
}

export function useSessionFeedback({
  connectionId,
  connStatus,
  enabled,
  steeredMessageIds,
  onResendAsPrompt,
  extensionsEnabled = false,
  onResendExchange,
}: UseSessionFeedbackArgs): UseSessionFeedback {
  const t = useTranslations("LiveFeedback")
  const tExt = useTranslations("extensions.X3")
  const [notes, setNotes] = useState<FeedbackItem[]>([])
  const [submitting, setSubmitting] = useState(false)
  const [dialogOpen, setDialogOpen] = useState(false)
  // Whether THIS agent actually has the `check_user_feedback` tool (from the
  // snapshot). The authoritative gate — enabling the feature mid-session can't
  // retrofit the tool onto an already-running agent. Starts false until the
  // snapshot confirms.
  const [toolAvailable, setToolAvailable] = useState(false)
  // Whether notes ride the native `_session/steering` push channel for THIS
  // session (backend-synthesized from advertisement + registry policy +
  // runtime version proof — never re-derived from agent type here). Same
  // monotonic-upgrade discipline as `toolAvailable` for SNAPSHOT reads
  // (hydrate + self-heal only ever flip it true; the synchronous reset on
  // connection change flips it back). The ONE downgrade signal is the submit
  // RESULT (see `reconcileChannel`): a `pending` item on a supposedly-native
  // session means the backend downgraded mid-session (startedNewTurn), and
  // leaving this true would keep offering "insert into current turn" while
  // notes actually land on the pull path.
  const [nativeSteering, setNativeSteering] = useState(false)
  // Latch for that downgrade: once set, a stale pre-downgrade snapshot that
  // resolves late can never flip the channel back to native. Reset with the
  // rest of the per-connection state.
  const steeringDowngradedRef = useRef(false)
  // Latest-connection guard for the post-submit channel verification below: a
  // verify read that resolves after the user switched connections must not
  // latch the NEW connection's state.
  const connectionIdRef = useRef(connectionId)
  // Settlement events may precede the submit result or snapshot containing the note.
  const settlements = useRef(new Map<string, FeedbackSettlement>())
  // Keep the sender's original attachment blocks for an explicit retry if the
  // adapter rejects a submitted prompt. Snapshots may trim large attachments.
  const submittedBlocks = useRef(new Map<string, PromptInputBlock[]>())
  // Ids the user retired from the expired list (resent as a message, or
  // dismissed). Tombstoned rather than merely filtered out of `notes` for the
  // same reason as the settlement records: a reconnect re-hydrates from the snapshot,
  // which still carries the note until the next turn clears it backend-side,
  // and a row the user already dealt with must not come back.
  const dismissedRef = useRef<Set<string>>(new Set())
  // Latest notes, for the id → text lookup `resendNote` needs. A ref keeps
  // that callback's identity stable across every note append, which the
  // returned memo (and the list's props) would otherwise churn on.
  const notesRef = useRef<FeedbackItem[]>(notes)
  // Both "latest value" refs are synced in a layout effect rather than during
  // render; every reader runs after an await or in a click handler, so always
  // after the commit.
  useLayoutEffect(() => {
    connectionIdRef.current = connectionId
    notesRef.current = notes
  })
  // Bumped on every new turn (`user_message`). A snapshot fetch captures the
  // generation it started in; if a new turn lands before it resolves, its
  // (previous-turn) notes are discarded — feedback is turn-scoped and the new
  // turn already cleared them, so applying the stale snapshot would resurrect
  // them.
  const turnGenRef = useRef(0)
  // The turn notes are for now: aborted when another one starts, or the view
  // leaves the connection and hears of none.
  const turnRef = useRef(new AbortController())
  const endTurn = useCallback(() => {
    turnRef.current.abort()
    turnRef.current = new AbortController()
  }, [])
  useEffect(() => endTurn, [connectionId, endTurn])

  const isPrompting = connStatus === "prompting"

  const rememberNote = useCallback((item: FeedbackItem) => {
    if (dismissedRef.current.has(item.id)) return
    const reconciled = { ...item, ...settlements.current.get(item.id) }
    setNotes((prev) =>
      prev.some((n) => n.id === item.id) ? prev : [...prev, reconciled]
    )
  }, [])

  // Reset on connection change, then hydrate from the snapshot: recover pending
  // notes (a refresh / second mid-turn viewer won't get the one-shot
  // `feedback_submitted` events) AND read the agent's real feedback-tool
  // capability. Live events arriving before the fetch resolves are preserved
  // (live wins in the merge); consumed-id tombstones override stale `pending`.
  useEffect(() => {
    // The per-connection reset pairs with the snapshot fetch below and with
    // the ref latches reset beside it.
    /* eslint-disable react-hooks/set-state-in-effect */
    setNotes([])
    setToolAvailable(false)
    setNativeSteering(false)
    /* eslint-enable react-hooks/set-state-in-effect */
    steeringDowngradedRef.current = false
    settlements.current.clear()
    submittedBlocks.current.clear()
    // `dismissedRef` deliberately survives this reset: note ids are uuids, so a
    // carried-over tombstone can never suppress another connection's row, and
    // keeping it is what stops a re-hydrate (same connection, feature flag
    // toggled off and on) from resurrecting a row the user already retired. It
    // is bounded by the per-turn clear below.
    if (!enabled || !connectionId) return
    let cancelled = false
    const startGen = turnGenRef.current
    void acpGetSessionSnapshot(connectionId)
      .then((snap) => {
        if (cancelled || !snap) return
        // Tool availability is fixed at launch and only ever upgrades to true.
        // Never overwrite a confirmed `true` with a stale `false` from a read
        // that raced the spawn — the synchronous reset above is the only place
        // it goes back to false (on connection / feature-flag change).
        if (snap.feedback_tool_available) setToolAvailable(true)
        if (snap.native_steering_available && !steeringDowngradedRef.current) {
          setNativeSteering(true)
        }
        // A new turn started while the fetch was in flight — the snapshot holds
        // the previous turn's (already-cleared) notes; drop them.
        if (turnGenRef.current !== startGen) return
        const hydrated = (snap.feedback ?? []).filter(
          (n) => !dismissedRef.current.has(n.id)
        )
        if (hydrated.length === 0) return
        const reconciled = hydrated.map((n) => ({
          ...n,
          ...settlements.current.get(n.id),
        }))
        setNotes((prev) => mergeNotes(reconciled, prev))
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [connectionId, enabled])

  // Self-heal capability flags. The hydrate above is keyed on `connectionId`,
  // which appears the moment a NEW conversation's connection is created — while
  // it's still "connecting", BEFORE the backend sets `feedback_tool_available`
  // / `native_steering_available` at spawn. That first read returns false and
  // would never refresh, leaving the "+" entry permanently disabled. Once the
  // connection is actually live, re-read (only while either is still unknown —
  // a `false` no-ops so this can't loop, and it stops once both are known).
  useEffect(() => {
    if (!enabled || !connectionId || (toolAvailable && nativeSteering)) return
    if (connStatus !== "connected" && connStatus !== "prompting") return
    let cancelled = false
    void acpGetSessionSnapshot(connectionId)
      .then((snap) => {
        if (cancelled) return
        // Monotonic upgrade only (see hydrate effect) — no downgrade, no flicker.
        if (snap?.feedback_tool_available) setToolAvailable(true)
        if (snap?.native_steering_available && !steeringDowngradedRef.current) {
          setNativeSteering(true)
        }
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [enabled, connectionId, connStatus, toolAvailable, nativeSteering])

  // Build the note list from the live event stream, scoped to this connection.
  useAcpEvent(
    useCallback(
      (envelope) => {
        if (envelope.connection_id !== connectionId) return
        switch (envelope.type) {
          case "feedback_submitted": {
            rememberNote(envelope.item)
            break
          }
          case "feedback_consumed": {
            const ids = new Set(envelope.ids)
            const at = envelope.delivered_at
            for (const id of ids) {
              settlements.current.set(id, {
                status: "delivered",
                delivered_at: at,
              })
              submittedBlocks.current.delete(id)
            }
            setNotes((prev) =>
              prev.map((n) =>
                ids.has(n.id)
                  ? { ...n, status: "delivered", delivered_at: at }
                  : n
              )
            )
            break
          }
          case "feedback_failed": {
            const failure = {
              status: "failed" as const,
              delivery_error: envelope.message,
            }
            settlements.current.set(envelope.id, failure)
            setNotes((prev) =>
              prev.map((n) => (n.id === envelope.id ? { ...n, ...failure } : n))
            )
            break
          }
          case "user_message": {
            // A new turn started — notes are turn-scoped, mirror the backend
            // clear so a fresh turn begins empty. Bump the generation so an
            // in-flight snapshot fetch from the previous turn can't re-add them.
            //
            // Except a rejected native prompt: the composer cleared its draft
            // on submit, so the note is the user's only copy, and a queued
            // message can start this turn before they saw the rejection. It
            // stays here (with its blocks) until resent or dismissed.
            turnGenRef.current += 1
            endTurn()
            const failed = new Set(
              [...settlements.current]
                .filter(([, settlement]) => settlement.status === "failed")
                .map(([id]) => id)
            )
            setNotes((prev) =>
              prev.filter((n) => n.status === "failed" || failed.has(n.id))
            )
            for (const id of settlements.current.keys())
              if (!failed.has(id)) settlements.current.delete(id)
            for (const id of submittedBlocks.current.keys())
              if (!failed.has(id)) submittedBlocks.current.delete(id)
            // The backend cleared these notes too, so their tombstones have
            // nothing left to guard — dropping them bounds the set.
            dismissedRef.current = new Set()
            break
          }
        }
      },
      [connectionId, endTurn, rememberNote]
    )
  )

  // Read the authoritative snapshot once and converge SILENTLY when it reports
  // the flag off: the next render stops offering "insert into current turn"
  // and the dialog copy reverts to pull.
  const recheckChannel = useCallback(() => {
    const cid = connectionId
    if (!cid || !nativeSteering || connectionIdRef.current !== cid) return
    void acpGetSessionSnapshot(cid)
      .then((snap) => {
        // Explicit `false` only — an older server omits the field entirely
        // (undefined), which must not read as a downgrade.
        if (
          connectionIdRef.current === cid &&
          snap &&
          snap.native_steering_available === false
        ) {
          steeringDowngradedRef.current = true
          setNativeSteering(false)
        }
      })
      .catch(() => {})
  }, [nativeSteering, connectionId])

  // Converge the channel from a submit RESULT. Two signals:
  //
  // * A `pending` item on a supposedly-native session PROVES the backend
  //   already downgraded (`startedNewTurn` earlier) and rerouted THIS note
  //   to the pull path — flip immediately and tell the user the delivery
  //   semantics changed (their "insert now" became a waiting note; the note
  //   itself is safe, recorded and listed).
  // * A `delivered` item is ambiguous: the downgrade round ITSELF returns
  //   delivered (the detached turn consumed the content) while the backend
  //   flag flips false before the reply — indistinguishable from a healthy
  //   injection by status alone. So every native-session submit re-checks the
  //   channel. (No toast — that round's note WAS consumed by the agent.)
  //
  // A submit rejected with "no active turn" re-checks it as well: that is the
  // answer of an agent that turned out to take no message during a turn, too.
  //
  // Both paths set the latch so a stale pre-downgrade snapshot can never
  // flip the channel back (see `steeringDowngradedRef`).
  const reconcileChannel = useCallback(
    (item: FeedbackItem) => {
      // Stale-closure guard: a submit that resolves after the user switched
      // connections captured the OLD connection's context, but the state and
      // latch it would mutate now belong to the NEW one — bail out entirely
      // (both branches), or connection B would lose its native entry over
      // connection A's late result.
      if (connectionIdRef.current !== connectionId) return
      if (!nativeSteering) return
      if (item.status === "pending") {
        steeringDowngradedRef.current = true
        setNativeSteering(false)
        toast.info(t("channelDowngraded"))
        return
      }
      recheckChannel()
    },
    [nativeSteering, connectionId, recheckChannel, t]
  )

  const submit = useCallback(
    async (rawText: string) => {
      const text = rawText.trim()
      if (!text || submitting || !connectionId) return
      // Eligibility can drop while the dialog is open (e.g. the feature is
      // toggled off in another window). Don't send into a disabled / unsupported
      // session — close the dialog instead. NOTE: a merely-ended turn keeps
      // `enabled`/`toolAvailable` true, so it still flows to the submit below,
      // which finds the turn over.
      if (!enabled || (!toolAvailable && !nativeSteering)) {
        setDialogOpen(false)
        return
      }
      setSubmitting(true)
      const generation = turnGenRef.current
      try {
        const item = await submitSessionFeedback(
          connectionId,
          text,
          null,
          randomUUID(),
          turnRef.current.signal
        )
        if (
          connectionIdRef.current === connectionId &&
          generation === turnGenRef.current
        ) {
          reconcileChannel(item)
          rememberNote(item)
        }
        setDialogOpen(false)
      } catch (err: unknown) {
        if (isNoActiveTurnRejection(err)) recheckChannel()
        const held = heldPromptOf(err)
        if (err instanceof PromptDeniedError) {
          // An extension refused the note (or the turn was stopped while it
          // was admitted): nothing was recorded. The dialog stays open with
          // the text, and says why when it was refused.
          if (!err.cancelled) {
            notify({
              level: "warning",
              key: `feedback-denied:${connectionId}`,
              title: tExt("noteDenied"),
              description: err.reason,
            })
          }
        } else if (held && onResendAsPrompt) {
          // The turn ended between opening the dialog and sending, and the
          // backend holds the note as a prompt it already admitted.
          onResendAsPrompt(held)
          setDialogOpen(false)
          toast.info(t("turnEndedResent"))
        } else if (isNoActiveTurnRejection(err)) {
          // It was written for the turn that is over: what to do with it now
          // is the user's to say, so the dialog keeps the text.
          toast.info(t("turnEnded"))
        } else {
          notify({
            level: "error",
            key: `feedback-submit-failed:${connectionId}`,
            title: t("submitFailed"),
            description: toErrorMessage(err),
          })
        }
      } finally {
        setSubmitting(false)
      }
    },
    [
      submitting,
      connectionId,
      enabled,
      toolAvailable,
      nativeSteering,
      onResendAsPrompt,
      recheckChannel,
      reconcileChannel,
      rememberNote,
      t,
      tExt,
    ]
  )

  // Composer-facing raw submit. Unlike `submit` (dialog-shaped: swallows
  // errors into toasts and settles the turn-end race itself), this RETHROWS
  // everything so the composer can run its own policy. Shared with
  // `submit`: the optimistic note append and the channel reconciliation.
  const steer = useCallback(
    async (
      rawText: string,
      blocks?: PromptInputBlock[]
    ): Promise<FeedbackItem> => {
      const text = rawText.trim()
      if (!text || !connectionId) {
        throw new Error("nothing to steer")
      }
      const generation = turnGenRef.current
      let item: FeedbackItem
      try {
        item = await submitSessionFeedback(
          connectionId,
          text,
          blocks,
          randomUUID(),
          turnRef.current.signal
        )
      } catch (err: unknown) {
        if (isNoActiveTurnRejection(err)) recheckChannel()
        throw err
      }
      // A resolution that landed after a connection switch must not touch the
      // new connection's channel state or note list (reconcileChannel guards
      // itself too; the append needs the same protection).
      if (connectionIdRef.current !== connectionId) return item
      // A rejection can arrive, and a queued message start the next turn,
      // before this response does. The failed note outlives that turn, so it
      // still needs the original draft for its retry.
      const failed = settlements.current.get(item.id)?.status === "failed"
      if (generation === turnGenRef.current || failed) {
        reconcileChannel(item)
        // Optimistically add; the broadcast event dedups against this by id.
        if (
          blocks &&
          item.status === "sent" &&
          settlements.current.get(item.id)?.status !== "delivered"
        ) {
          submittedBlocks.current.set(item.id, blocks)
        }
        rememberNote(item)
      }
      return item
    },
    [connectionId, recheckChannel, reconcileChannel, rememberNote]
  )

  const openDialog = useCallback(() => setDialogOpen(true), [])
  const closeDialog = useCallback(() => setDialogOpen(false), [])

  // Retire an expired row. Tombstone first, then drop it — the note stays
  // recorded backend-side (nothing here un-submits it), this only settles what
  // the user is still being asked about.
  const dismissNote = useCallback((id: string) => {
    dismissedRef.current.add(id)
    // Retired for good: a failure settlement would otherwise carry the row
    // past the next turn, whose reset drops this tombstone.
    settlements.current.delete(id)
    submittedBlocks.current.delete(id)
    setNotes((prev) => prev.filter((n) => n.id !== id))
  }, [])

  // Salvage an expired row as an ordinary message. `onResendAsPrompt` is the
  // same queue hand-off the dialog's turn-end race uses, and the queue
  // auto-flushes against a connected session — so on an already-finished turn
  // this sends immediately rather than parking.
  //
  // With extensions on, the note was admitted when it was submitted, so it is
  // not resent as text (its hooks would run twice): it is traded for a
  // one-time prompt handle, and the queue sends that (plan §7.3 "resend").
  // Each resend gets a handle of its own, and the backend keeps each original
  // until it is sent, so a second queued resend outlives the turn the first
  // one starts.
  const resendNote = useCallback(
    (id: string) => {
      // Tombstone first, not `notesRef`: two clicks landing in the same tick
      // both still see the note (the row only leaves on the next render), and
      // resending is the one action here that must not happen twice.
      if (dismissedRef.current.has(id)) return
      const note = notesRef.current.find((n) => n.id === id)
      if (!note) return
      dismissedRef.current.add(id)
      settlements.current.delete(id)
      setNotes((prev) => prev.filter((n) => n.id !== id))
      // The note's own draft, attachments included: what a resend without a
      // handle sends.
      const blocks = submittedBlocks.current.get(id) ?? note.blocks
      submittedBlocks.current.delete(id)
      const draft = blocks?.length ? blocks : undefined
      const resend = onResendAsPrompt
      if (!resend) return
      // A native prompt the agent rejected never reached it and was never
      // kept as an admitted original: the composer let go of its draft on
      // submit, so this note's draft (attachments included) is the only copy.
      // It goes as a fresh prompt and is admitted like one.
      if (!extensionsEnabled || !connectionId || note.status === "failed") {
        resend(plainResend(note.text), draft)
        return
      }
      const startGen = turnGenRef.current
      onResendExchange?.(true)
      void exchangeSessionFeedbackHandle(connectionId, id)
        .then(
          (reroute) =>
            reroute.handle
              ? resend(reroute)
              : resend(plainResend(reroute.display.text), draft),
          (error: unknown) => {
            // No handle this time. The note's text is the display copy,
            // extension additions included, so it is never resent in the
            // original's place; the user is told. A failure worth a retry
            // brings the note back as the unread note it still is (while its
            // turn and connection last, and unless the agent read it
            // meanwhile); a definitive one (the note is gone) does not.
            console.error("[LiveFeedback] exchange feedback handle:", error)
            notify({
              level: "error",
              key: `feedback-resend-failed:${connectionId}`,
              title: tExt("resendFailed"),
              description: toErrorMessage(error),
            })
            if (
              !isPromptHandleRejection(error) &&
              turnGenRef.current === startGen &&
              connectionIdRef.current === connectionId &&
              settlements.current.get(id)?.status !== "delivered"
            ) {
              dismissedRef.current.delete(id)
              if (draft) submittedBlocks.current.set(id, draft)
              setNotes((prev) =>
                prev.some((n) => n.id === id) ? prev : [...prev, note]
              )
            }
          }
        )
        .finally(() => onResendExchange?.(false))
    },
    [onResendAsPrompt, extensionsEnabled, connectionId, onResendExchange, tExt]
  )

  // `connectionId` belongs here, not only in `canSubmit`: a note rides
  // `submitSessionFeedback(connectionId, …)`, so without one there is no
  // channel to offer — the composer would surface a mid-turn send whose only
  // possible outcome is `steer`'s "nothing to steer" rejection.
  const steerAvailable =
    Boolean(connectionId) && (toolAvailable || nativeSteering)
  const canSubmit = enabled && steerAvailable && isPrompting
  const channel: "native" | "pull" = nativeSteering ? "native" : "pull"
  // Drop the notes the transcript is already rendering as user turns. Kept as
  // a derivation rather than a filter on `setNotes` so a note stays recoverable
  // as a strip if the transcript never took it.
  const unadoptedNotes = useMemo(() => {
    if (!steeredMessageIds || steeredMessageIds.length === 0) return notes
    const adopted = new Set(steeredMessageIds)
    const remaining = notes.filter(
      (n) => n.status === "failed" || !adopted.has(n.id)
    )
    return remaining.length === notes.length ? notes : remaining
  }, [notes, steeredMessageIds])
  // Past the turn, only an UNREAD note still has something to offer: a
  // delivered one was read and retires with the turn it steered. The unread
  // ones stay up in the expired form — the list used to require `isPrompting`
  // outright, which is how a note the agent never got to vanished without a
  // word (and the next turn then cleared it for good).
  const unsettledNotes = useMemo(
    () =>
      unadoptedNotes.filter(
        (n) => n.status === "pending" || n.status === "failed"
      ),
    [unadoptedNotes]
  )
  // A live, IDLE session is the only proof the turn actually ended. Not merely
  // `!isPrompting`: a mid-turn attach hydrates while the entry is still
  // `connecting` (`CONNECTION_CREATED` seeds it), and `markConnectionGone`
  // flips to `disconnected` precisely when the terminal event never arrived —
  // both can read "not prompting" with the agent still running and the note
  // still consumable. Calling that expired is the expensive mistake: the user
  // resends a copy, the agent then reads the original, and the same
  // instruction lands twice. So the ambiguous states keep the historical hide.
  const turnEnded = connStatus === "connected"
  const visibleNotes = turnEnded ? unsettledNotes : unadoptedNotes
  const showList = visibleNotes.length > 0 && (isPrompting || turnEnded)
  const notesExpired =
    turnEnded && visibleNotes.some((n) => n.status === "pending")

  return useMemo(
    () => ({
      notes: visibleNotes,
      featureEnabled: enabled,
      canSubmit,
      channel,
      steerAvailable,
      showList,
      notesExpired,
      resendNote,
      dismissNote,
      submitting,
      dialogOpen,
      openDialog,
      closeDialog,
      submit,
      steer,
    }),
    [
      visibleNotes,
      enabled,
      canSubmit,
      channel,
      steerAvailable,
      showList,
      notesExpired,
      resendNote,
      dismissNote,
      submitting,
      dialogOpen,
      openDialog,
      closeDialog,
      submit,
      steer,
    ]
  )
}
