"use client"

// Event intake: the `agent://event` stream onto the conversations' transcripts
// (`AgentEventIntake`), and the cadence its deltas coalesce at.

import type {
  AgentEvent,
  AgentRequest,
  EventEnvelope,
  RequestId,
  SnapshotSince,
  TranscriptSnapshot,
} from "@/lib/agent-contract"
import { isKeptQuestion } from "@/lib/kept-questions"
import {
  isRebindUnsure,
  mergeChanges,
  transcriptFromSnapshot,
  type AgentEventBatchEntry,
  type ClientTranscript,
} from "@/stores/conversation-runtime-store"

/** One display frame: the narrowest window streaming deltas coalesce into. */
export const STREAM_FLUSH_FRAME_MS = 16
/**
 * The widest — about five batches a second.
 *
 * Kept well under the 500 ms sample period of the tok/s gauge
 * (`useTokenOutputSpeed`), which reads the running turn on its own clock: at
 * most one window's worth of text can be un-flushed when it samples, so the
 * reading stays accurate. Raising this past ~250 ms would make that gauge
 * sawtooth, and is not a free knob.
 */
export const STREAM_FLUSH_MAX_MS = 192
/** Characters of re-rendered live content that buy one more frame. */
const STREAM_FLUSH_CHARS_PER_FRAME = 8 * 1024
/**
 * Deltas one connection may coalesce before the window is cut short. A safety
 * valve for a burst the timer can't keep up with, not a cadence knob — it
 * bounds one connection's unrendered backlog, so it is per connection like the
 * window it pre-empts.
 */
export const STREAM_QUEUE_CAP = 256

/**
 * How long streaming deltas coalesce before one batch lands, given the length
 * of the text that batch grows, which it re-renders whole.
 *
 * The cost is linear in that, and the window was a flat 16 ms — so the work a
 * turn cost grew with the SQUARE of its own output, while the rate it arrived
 * at stayed the same. Past a few tens of KB the renderer could no longer keep
 * up with the stream, which is #589: at ~300 tok/s the whole UI stops
 * responding, on hardware with plenty of headroom.
 *
 * Measured on a 300 tok/s stream, counting the characters re-rendered across
 * a turn: 30 s of output cost 32.5M before and 11.1M after; 120 s cost 518.8M
 * before and 59.9M after.
 *
 * Under 8 KB — nearly every reply — keeps the 16 ms window it has today. Past
 * that each further 8 KB buys one more frame, so the cost per second flattens
 * out instead of climbing with the answer.
 *
 * Nothing about WHAT gets delivered changes: the queue merges and dispatches
 * exactly as before, every chunk lands once and in order, and every other
 * event of the transcript — a tool card, a permission prompt, the end of a
 * turn — flushes the queue first, so none of them waits on this window and
 * none of them can land out of wire order.
 */
export function streamFlushDelayMs(liveRunChars: number): number {
  const frames = Math.max(
    1,
    Math.ceil(liveRunChars / STREAM_FLUSH_CHARS_PER_FRAME)
  )
  return Math.min(STREAM_FLUSH_MAX_MS, STREAM_FLUSH_FRAME_MS * frames)
}

export const MAX_BUFFERED_UNMAPPED_EVENTS_PER_CONNECTION = 64
export const MAX_BUFFERED_UNMAPPED_CONNECTIONS = 128

// ─── The transcript intake ───────────────────────────────────────────────

/** Envelopes one connection keeps while its snapshot loads. Past this the
 *  oldest go: the gap they leave is found on replay and loads the snapshot
 *  again. */
export const MAX_BUFFERED_AGENT_EVENTS_PER_CONNECTION = 4096

/** What the intake needs from its host (the connections provider). */
export interface AgentEventIntakeDeps {
  /** The runtime conversations showing the connection's transcript; empty
   *  while the connection belongs to none this client shows. */
  conversationsOf(connectionId: string): readonly number[]
  /** The connection's transcript snapshot (`getTranscriptSnapshot`); with
   *  `since`, what changed after it will do. */
  fetchSnapshot(
    connectionId: string,
    since?: SnapshotSince
  ): Promise<TranscriptSnapshot>
  /** Show a freshly loaded transcript. */
  setTranscript(conversationId: number, transcript: ClientTranscript): void
  /** The snapshot could not be loaded. It is tried again on the next envelope
   *  or reload, which an older backend never sends. */
  onSnapshotFailed?: (conversationId: number, error: unknown) => void
  /** Apply a batch on top of the transcript shown. */
  applyEvents(
    conversationId: number,
    connectionId: string,
    batch: AgentEventBatchEntry[]
  ): void
  /** The transcript shown, to size the coalescing window by. */
  currentTranscript(conversationId: number): ClientTranscript | null
  /**
   * A request opened that this client had not seen yet — on any connection
   * the stream carries, shown or not (a delegated sub-agent nobody opened, or
   * one this window has nothing to do with, which the host has to tell apart).
   * `conversationId` is the first conversation showing the connection, null
   * when none does.
   */
  onRequestOpened(
    connectionId: string,
    request: AgentRequest,
    conversationId: number | null
  ): void
  /** The model said or called something new, or (`callOnly`) a call it made
   *  goes on. Told of live events alone, before they are applied. */
  onProgress?: (connectionId: string, callOnly: boolean) => void
  /** The connection's open requests (`openRequestsOf`) changed. */
  onRequestsChanged?: (connectionId: string) => void
  setTimer?: (callback: () => void, ms: number) => unknown
  clearTimer?: (handle: unknown) => void
}

/** The callbacks a component hosting the intake makes while it renders. */
export type AgentEventIntakeHost = Required<
  Pick<
    AgentEventIntakeDeps,
    "conversationsOf" | "onRequestOpened" | "onProgress" | "onRequestsChanged"
  >
>

/** Why a connection's snapshot could not be loaded. */
export interface SnapshotFailure {
  error: unknown
}

/** What became of a load: `null` once the snapshot is shown, `"cancelled"` if
 *  it never will be, as the connection ended or no conversation shows it. */
export type SnapshotOutcome = SnapshotFailure | "cancelled" | null

interface ConnectionIntake {
  connectionId: string
  /** `ready` once a snapshot is shown and envelopes apply on top of it. */
  phase: "idle" | "loading" | "ready"
  /** The seq of the snapshot, or of the last envelope taken after it. */
  cursor: number
  /** Marks the transcript that is exactly what `cursor` says (it is the
   *  transcript's `loaded`): the one conversation showing the connection took
   *  every batch. `null` when none did, or several conversations show it. */
  shown: object | null
  /** The next snapshot is loaded whole, whatever is shown. */
  whole: boolean
  /** Envelopes waiting for the snapshot, in arrival order. */
  buffer: EventEnvelope[]
  /** Deltas taken but not yet applied: the batch the window coalesces. */
  pending: AgentEventBatchEntry[]
  timer: unknown
  /** The load under way; resolves with what became of it. */
  load: Promise<SnapshotOutcome> | null
  /** Load the snapshot once more when the one in flight lands: it may have
   *  been cut before what made this client ask again (a gap found while it
   *  replayed, a reload asked for meanwhile). */
  followUp: boolean
  /** The least `seq` a snapshot must reach (`requireSeq`), until one did. */
  needed: number
  /**
   * The open requests, in opening order, kept whether or not a conversation
   * shows the connection: `request.open` adds, `request.resolved` /
   * `request.withdrawn` remove, a snapshot replaces. What the attention
   * index and the request notice read.
   */
  requests: Map<RequestId, AgentRequest>
  /** The seq of the last envelope `requests` took, so a redelivered or
   *  replayed one is not taken twice. */
  requestSeq: number
  /** Requests this client has seen open (notified once each). */
  seen: Set<RequestId>
  /** A snapshot was shown before: requests a later one brings are news. */
  loadedOnce: boolean
}

const NO_REQUESTS: readonly AgentRequest[] = []

function isDelta(event: AgentEvent): boolean {
  return (
    event.type === "item.append_text" || event.type === "item.append_output"
  )
}

/**
 * The live side of the transcript: one `agent://event` stream for the app,
 * routed per connection onto the conversations showing it.
 *
 * - Envelopes wait until the connection's snapshot is shown; those at or
 *   below its `seq` are dropped, the rest applied on top in order.
 * - A gap (`seq > last + 1`) loads the snapshot once more and replays what
 *   arrived meanwhile; a gap found while one loads, or while its backlog
 *   replays, loads exactly one more. So does a `thread.truncate` at an item
 *   a partly loaded transcript doesn't hold, and an `item.rebind` of two
 *   items that were loaded, as which of them is newer is the server's to say.
 * - A snapshot loaded over what is shown already, as envelopes were or may
 *   have been missed, need only bring what changed since. Where it isn't sure
 *   what is shown, or the two don't fit together, and from a server that
 *   can't tell, the whole window comes and replaces it.
 * - `item.append_text` / `item.append_output` coalesce into one batch per
 *   window (`streamFlushDelayMs`, sized by the text the batch grows); any
 *   other event lands the pending deltas first, in the same batch.
 * - Every connection's open requests are kept as they arrive, shown or not
 *   (`openRequestsOf`). A `request.open` this client hasn't seen raises
 *   `onRequestOpened` once; the first snapshot's open requests are taken as
 *   seen, a later one's are news (they opened in a gap).
 */
export class AgentEventIntake {
  private readonly connections = new Map<string, ConnectionIntake>()
  /** The questions the backend keeps that this client saw open. */
  private readonly keptQuestions = new Set<RequestId>()

  constructor(private deps: AgentEventIntakeDeps) {}

  /** Set the callbacks of a host that has them only once it is rendered
   *  (`AgentEventIntakeHost`), and again whenever they change. */
  setHost(host: AgentEventIntakeHost): void {
    this.deps = { ...this.deps, ...host }
  }

  /** Take one envelope off the stream. */
  ingest(envelope: EventEnvelope): void {
    const c = this.stateOf(envelope.connection_id)
    this.trackRequests(c, envelope)
    this.take(c, envelope)
    if (c.phase === "idle") void this.loadSnapshot(c)
  }

  /**
   * The connection now shows in a conversation (or another one): load its
   * snapshot for it. A connection whose snapshot is already shown reloads,
   * so the new conversation gets the transcript too.
   */
  bind(connectionId: string): Promise<SnapshotOutcome> {
    const c = this.stateOf(connectionId)
    return this.loadSnapshot(c)
  }

  /**
   * Load the connection's whole snapshot again (`loadTranscript`, a stale page
   * cursor, a rewind before the loaded window). A load already under way
   * may predate what prompted this, so one more follows it, and that one's
   * outcome is the answer.
   */
  reload(connectionId: string): Promise<SnapshotOutcome> {
    const c = this.stateOf(connectionId)
    c.whole = true
    if (!c.load) return this.loadSnapshot(c)
    c.followUp = true
    // By the time a load resolves, the one that follows it is under way,
    // unless there is nothing left to load it for.
    return c.load.then(() => c.load ?? "cancelled")
  }

  /**
   * The connection's envelopes up to `seq` may never have been sent here
   * (its attach was answered at `seq`): a snapshot already on its way that
   * ends before it is followed by one more. Nothing else would show the gap
   * when the turn is over and no envelope follows.
   */
  requireSeq(connectionId: string, seq: number): void {
    const c = this.stateOf(connectionId)
    c.needed = Math.max(c.needed, seq)
  }

  /**
   * Whether every conversation showing the connection holds its transcript
   * up to `seq`, so that an attach answered at `seq` brings nothing to load.
   */
  isCurrent(connectionId: string, seq: number): boolean {
    const c = this.connections.get(connectionId)
    if (!c || c.phase !== "ready" || c.load || c.cursor < seq) return false
    const conversations = this.deps.conversationsOf(connectionId)
    return (
      conversations.length > 0 &&
      conversations.every(
        (id) => this.deps.currentTranscript(id)?.connectionId === connectionId
      )
    )
  }

  /** Apply the connection's pending deltas now (an event of the connection
   *  that renders against the transcript is about to land). */
  flush(connectionId: string): void {
    const c = this.connections.get(connectionId)
    if (c) this.flushPending(c)
  }

  /** The connection's open requests, oldest first; empty for a connection
   *  the stream never carried. */
  openRequestsOf(connectionId: string): readonly AgentRequest[] {
    const c = this.connections.get(connectionId)
    if (!c || c.requests.size === 0) return NO_REQUESTS
    return [...c.requests.values()]
  }

  /** The connection's session ended: nothing it asked can be answered any
   *  more. Its transcript state stays. */
  clearRequests(connectionId: string): void {
    const c = this.connections.get(connectionId)
    if (!c || c.requests.size === 0) return
    c.requests = new Map()
    this.deps.onRequestsChanged?.(connectionId)
  }

  /** The connection is gone (its session ended, it was removed): drop what
   *  is kept for it, its open requests included. */
  release(connectionId: string): void {
    const c = this.connections.get(connectionId)
    if (!c) return
    this.cancelTimer(c)
    this.connections.delete(connectionId)
    if (c.requests.size > 0) this.deps.onRequestsChanged?.(connectionId)
  }

  /** Whether the connection's snapshot is shown. */
  isReady(connectionId: string): boolean {
    return this.connections.get(connectionId)?.phase === "ready"
  }

  /** Drop everything kept (the host unmounts). A load still in flight
   *  lands nowhere; the intake takes envelopes again from scratch, so a
   *  remount (StrictMode) can keep using it. */
  dispose(): void {
    for (const c of this.connections.values()) this.cancelTimer(c)
    this.connections.clear()
  }

  // ── Internals ──

  private stateOf(connectionId: string): ConnectionIntake {
    let c = this.connections.get(connectionId)
    if (!c) {
      c = {
        connectionId,
        phase: "idle",
        cursor: 0,
        shown: null,
        whole: false,
        buffer: [],
        pending: [],
        timer: null,
        load: null,
        followUp: false,
        needed: 0,
        requests: new Map(),
        requestSeq: 0,
        seen: new Set(),
        loadedOnce: false,
      }
      this.connections.set(connectionId, c)
      this.evictUnshown()
    }
    return c
  }

  /** Bound the connections no conversation shows (a delegated child nobody
   *  opened): the oldest such one with nothing open goes. */
  private evictUnshown(): void {
    let unshown = 0
    let oldest: string | null = null
    for (const [id, c] of this.connections) {
      if (c.phase !== "idle") continue
      unshown += 1
      if (c.requests.size === 0) oldest ??= id
    }
    if (unshown > MAX_BUFFERED_UNMAPPED_CONNECTIONS && oldest !== null) {
      this.release(oldest)
    }
  }

  /** Whether `request` is a question this client saw open before, on this
   *  connection or another: one the backend keeps opens again on the next
   *  one, and is no news there. */
  private askedBefore(request: AgentRequest): boolean {
    if (!isKeptQuestion(request)) return false
    const known = this.keptQuestions.has(request.request_id)
    this.keptQuestions.add(request.request_id)
    return known
  }

  /** Keep the connection's open requests current with `envelope`, and
   *  announce a request this client sees open for the first time. */
  private trackRequests(c: ConnectionIntake, envelope: EventEnvelope): void {
    if (envelope.seq <= c.requestSeq) return
    c.requestSeq = envelope.seq
    if (envelope.type === "request.open") {
      const request = envelope.request
      c.requests.set(request.request_id, request)
      this.deps.onRequestsChanged?.(c.connectionId)
      if (c.seen.has(request.request_id)) return
      c.seen.add(request.request_id)
      if (!this.askedBefore(request)) this.announce(c, request)
    } else if (
      envelope.type === "request.resolved" ||
      envelope.type === "request.withdrawn"
    ) {
      c.seen.delete(envelope.request_id)
      if (c.requests.delete(envelope.request_id)) {
        this.deps.onRequestsChanged?.(c.connectionId)
      }
    }
  }

  private take(c: ConnectionIntake, envelope: EventEnvelope): void {
    if (c.phase !== "ready") {
      this.bufferEnvelope(c, envelope)
      return
    }
    if (envelope.seq <= c.cursor) return
    if (envelope.seq > c.cursor + 1 || this.isUnsure(c, envelope)) {
      // Something went missing, or can't be told here: start again from a
      // snapshot, holding what comes after it until then.
      this.flushPending(c)
      this.bufferEnvelope(c, envelope)
      this.reloadAfterGap(c)
      return
    }
    c.cursor = envelope.seq
    this.noteProgress(c, envelope)
    const entry: AgentEventBatchEntry = { seq: envelope.seq, event: envelope }
    if (isDelta(envelope)) {
      c.pending.push(entry)
      if (c.pending.length >= STREAM_QUEUE_CAP) this.flushPending(c)
      else this.schedule(c)
      return
    }
    const batch = c.pending.length > 0 ? [...c.pending, entry] : [entry]
    c.pending = []
    this.cancelTimer(c)
    this.apply(c, batch)
  }

  /** Whether what `event` comes to can't be told from what is shown. */
  private isUnsure(c: ConnectionIntake, event: AgentEvent): boolean {
    if (event.type !== "item.rebind") return false
    const { from, to } = event
    return this.deps.conversationsOf(c.connectionId).some((id) => {
      const t = this.deps.currentTranscript(id)
      return t !== null && isRebindUnsure(t, from, to)
    })
  }

  private noteProgress(c: ConnectionIntake, event: AgentEvent): void {
    if (event.type === "item.append_text") {
      this.deps.onProgress?.(c.connectionId, false)
    } else if (event.type === "item.append_output") {
      this.deps.onProgress?.(c.connectionId, true)
    } else if (event.type === "item.upsert") {
      const { item } = event
      const call = item.type === "tool_call"
      if (
        !call &&
        item.type !== "assistant_text" &&
        item.type !== "reasoning"
      ) {
        return
      }
      const known = this.deps
        .conversationsOf(c.connectionId)
        .some((id) => this.deps.currentTranscript(id)?.index.has(item.id))
      // A text restated or closed is not a new word of it.
      if (!known || call) this.deps.onProgress?.(c.connectionId, known)
    }
  }

  private bufferEnvelope(c: ConnectionIntake, envelope: EventEnvelope): void {
    const cap =
      this.deps.conversationsOf(c.connectionId).length > 0
        ? MAX_BUFFERED_AGENT_EVENTS_PER_CONNECTION
        : MAX_BUFFERED_UNMAPPED_EVENTS_PER_CONNECTION
    c.buffer.push(envelope)
    if (c.buffer.length > cap) c.buffer.splice(0, c.buffer.length - cap)
  }

  private schedule(c: ConnectionIntake): void {
    if (c.timer !== null) return
    const delay = streamFlushDelayMs(this.pendingChars(c))
    const setTimer =
      this.deps.setTimer ?? ((cb: () => void, ms: number) => setTimeout(cb, ms))
    c.timer = setTimer(() => {
      c.timer = null
      this.flushPending(c)
    }, delay)
  }

  /** The length of the text the next batch grows, as shown now: what its
   *  re-render costs (see `streamFlushDelayMs`). */
  private pendingChars(c: ConnectionIntake): number {
    const last = c.pending[c.pending.length - 1]?.event
    if (!last || last.type !== "item.append_text") return 0
    for (const conversationId of this.deps.conversationsOf(c.connectionId)) {
      const t = this.deps.currentTranscript(conversationId)
      const pos = t?.index.get(last.item_id)
      if (!t || pos === undefined) continue
      const item = t.items[pos]
      if ("text" in item && typeof item.text === "string") {
        return item.text.length
      }
      return 0
    }
    return 0
  }

  private cancelTimer(c: ConnectionIntake): void {
    if (c.timer === null) return
    const clearTimer =
      this.deps.clearTimer ??
      ((handle: unknown) =>
        clearTimeout(handle as ReturnType<typeof setTimeout>))
    clearTimer(c.timer)
    c.timer = null
  }

  private flushPending(c: ConnectionIntake): void {
    this.cancelTimer(c)
    if (c.pending.length === 0) return
    const batch = c.pending
    c.pending = []
    this.apply(c, batch)
  }

  /** A gap: one snapshot load, or one more after the load in flight (its
   *  snapshot may be cut before the gap — the backlog it replays found it). */
  private reloadAfterGap(c: ConnectionIntake): void {
    if (c.load) {
      c.followUp = true
      c.phase = "loading"
      return
    }
    void this.loadSnapshot(c)
  }

  private apply(c: ConnectionIntake, batch: AgentEventBatchEntry[]): void {
    let reload = false
    // Shown nowhere for now, or elsewhere: what was shown misses this batch.
    if (this.shownBy(c) === null) c.shown = null
    for (const conversationId of this.deps.conversationsOf(c.connectionId)) {
      // A rewind to an item before the loaded window cuts turns this client
      // doesn't hold: what is left of the transcript is the server's to say.
      const before = this.deps.currentTranscript(conversationId)
      if (
        before &&
        before.older !== null &&
        batch.some(
          ({ event }) =>
            event.type === "thread.truncate" && !before.index.has(event.item_id)
        )
      ) {
        reload = true
      }
      this.deps.applyEvents(conversationId, c.connectionId, batch)
    }
    if (reload) void this.reload(c.connectionId)
  }

  /** Once per request, however many conversations show the connection. */
  private announce(c: ConnectionIntake, request: AgentRequest): void {
    const conversationId = this.deps.conversationsOf(c.connectionId)[0]
    this.deps.onRequestOpened(c.connectionId, request, conversationId ?? null)
  }

  /** The transcript shown, if it is exactly what the cursor says. */
  private shownBy(c: ConnectionIntake): ClientTranscript | null {
    const conversations = this.deps.conversationsOf(c.connectionId)
    if (c.shown === null || conversations.length !== 1) return null
    const t = this.deps.currentTranscript(conversations[0])
    return t?.loaded === c.shown ? t : null
  }

  private loadSnapshot(c: ConnectionIntake): Promise<SnapshotOutcome> {
    if (c.load) return c.load
    if (this.deps.conversationsOf(c.connectionId).length === 0) {
      // Nobody shows it yet: keep its envelopes until a conversation does.
      c.phase = "idle"
      return Promise.resolve("cancelled")
    }
    // What was taken before this point is in the snapshot the server cuts
    // now; what arrives from here on waits for it.
    this.flushPending(c)
    c.phase = "loading"
    const shown = c.whole ? null : this.shownBy(c)
    c.whole = false
    // An item out of step is only put right by the whole of it.
    const held = shown && shown.resync.size === 0 ? shown : null
    const fetched = held
      ? this.deps.fetchSnapshot(c.connectionId, {
          seq: Math.min(c.cursor, held.pagedSeq),
          older: held.older,
        })
      : this.deps.fetchSnapshot(c.connectionId)
    const load: Promise<SnapshotOutcome> = fetched
      .then((snapshot): SnapshotOutcome => {
        if (this.connections.get(c.connectionId) !== c) return "cancelled"
        // Into the transcript it was asked for, not what is shown by now: a
        // page or an item read meanwhile can be of another state.
        const transcript = snapshot.changes
          ? held && mergeChanges(held, snapshot)
          : transcriptFromSnapshot(snapshot, c.connectionId)
        if (transcript) {
          this.show(c, transcript)
        } else {
          // They don't fit: all of it, next.
          c.whole = true
          c.followUp = true
        }
        return null
      })
      .catch((error: unknown): SnapshotOutcome => {
        if (this.connections.get(c.connectionId) !== c) return "cancelled"
        console.warn("[acp-intake] transcript snapshot:", error)
        // Tried again on the next envelope or reload.
        c.phase = "idle"
        if (!held) c.whole = true
        for (const id of this.deps.conversationsOf(c.connectionId)) {
          this.deps.onSnapshotFailed?.(id, error)
        }
        return { error }
      })
      .finally(() => {
        if (c.load !== load) return
        c.load = null
        if (c.followUp && this.connections.get(c.connectionId) === c) {
          c.followUp = false
          void this.loadSnapshot(c)
        }
      })
    c.load = load
    return load
  }

  private show(c: ConnectionIntake, transcript: ClientTranscript): void {
    const conversations = this.deps.conversationsOf(c.connectionId)
    // The snapshot's open requests replace the ones kept; those envelopes
    // after it already took (still waiting in the buffer) stand on top. Only
    // then is it known what is news: a request announced before and resolved
    // while the snapshot loaded is in the snapshot, but no longer open.
    const requests = new Map<RequestId, AgentRequest>()
    for (const request of transcript.openRequests) {
      requests.set(request.request_id, request)
    }
    for (const envelope of c.buffer) {
      if (envelope.seq <= transcript.seq) continue
      if (envelope.type === "request.open") {
        requests.set(envelope.request.request_id, envelope.request)
      } else if (
        envelope.type === "request.resolved" ||
        envelope.type === "request.withdrawn"
      ) {
        requests.delete(envelope.request_id)
      }
    }
    const fresh: AgentRequest[] = []
    for (const request of requests.values()) {
      if (c.seen.has(request.request_id)) continue
      c.seen.add(request.request_id)
      if (!this.askedBefore(request) && c.loadedOnce) fresh.push(request)
    }
    const changed = !sameRequests(c.requests, requests)
    c.requests = requests
    c.requestSeq = Math.max(c.requestSeq, transcript.seq)
    c.cursor = transcript.seq
    c.shown = conversations.length === 1 ? transcript.loaded : null
    c.phase = "ready"
    c.loadedOnce = true
    for (const conversationId of conversations) {
      this.deps.setTranscript(conversationId, transcript)
    }
    if (changed) this.deps.onRequestsChanged?.(c.connectionId)
    for (const request of fresh) this.announce(c, request)
    // What arrived while it loaded, on top (a gap in it loads once more).
    const buffered = c.buffer
    c.buffer = []
    for (const envelope of buffered) this.take(c, envelope)
    if (transcript.seq < c.needed) c.followUp = true
    c.needed = 0
  }
}

function sameRequests(
  a: ReadonlyMap<RequestId, AgentRequest>,
  b: ReadonlyMap<RequestId, AgentRequest>
): boolean {
  if (a.size !== b.size) return false
  const left = [...a.keys()]
  const right = [...b.keys()]
  return left.every((id, i) => id === right[i] && a.get(id) === b.get(id))
}
