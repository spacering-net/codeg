import type { EventEnvelope, LiveSessionSnapshot } from "@/lib/types"
import { randomUUID } from "@/lib/utils"
import type {
  AttachDetachReason,
  AttachHandlers,
  AttachOptions,
  EventStream,
  EventStreamSubscription,
} from "./types"

/**
 * Wire shape of the server-→-client attach protocol frames. Mirrors
 * `ServerMsg` in `src-tauri/src/web/ws_attach.rs`. Each frame carries the
 * `subscription_id` it belongs to so a single WebSocket multiplexes many
 * independent connection streams.
 */
type ServerAttachFrame =
  | {
      type: "snapshot"
      subscription_id: string
      connection_id: string
      snapshot: LiveSessionSnapshot
      event_seq: number
      transcript_seq?: number
    }
  | {
      type: "replay"
      subscription_id: string
      connection_id: string
      events: EventEnvelope[]
      high_water_seq: number
      transcript_seq?: number
    }
  | {
      type: "event"
      subscription_id: string
      envelope: EventEnvelope
    }
  | {
      type: "detached"
      subscription_id: string
      reason: AttachDetachReason
    }
  | { type: "pong" }

/**
 * Hook the EventStream needs from its host transport. Decoupled so the
 * stream doesn't reach into WebTransport internals.
 */
export interface AttachTransportHost {
  /** True if the underlying WS is currently in OPEN state. */
  isWsOpen(): boolean
  /**
   * Send a JSON-encoded frame over the WS. No-op (returns false) if the
   * WS isn't open — the stream relies on the `onWsReady` callback to
   * re-issue attach frames once the connection is back.
   */
  sendFrame(frame: object): boolean
  /**
   * Register a callback invoked every time the WS transitions to OPEN
   * (initial connect and every reconnect). Returns an unsubscribe fn.
   */
  onWsReady(callback: () => void): () => void
}

interface ActiveSub {
  connectionId: string
  /**
   * Highest `seq` consumed for this subscription. Updated on every
   * snapshot / replay / event delivery. Used as `since_seq` when
   * re-attaching after a reconnect.
   */
  lastAppliedSeq: number | undefined
  handlers: AttachHandlers
}

export class WebEventStream implements EventStream {
  private subs = new Map<string, ActiveSub>()
  private unbindWsReady: (() => void) | null

  constructor(private host: AttachTransportHost) {
    // Re-attach all live subscriptions on every WS-ready transition. On
    // the initial connect this catches up subs that called attach() before
    // the WS opened; on reconnect it carries the running `lastAppliedSeq`
    // so the server can pick replay vs. snapshot.
    this.unbindWsReady = host.onWsReady(() => this.reattachAll())
  }

  attach(
    connectionId: string,
    options: AttachOptions,
    handlers: AttachHandlers
  ): EventStreamSubscription {
    const subscriptionId = randomUUID()
    this.subs.set(subscriptionId, {
      connectionId,
      lastAppliedSeq: options.sinceSeq,
      handlers,
    })
    // If the WS is already open, send the attach frame immediately;
    // otherwise the `onWsReady` hook will replay it on next open.
    if (this.host.isWsOpen()) {
      this.sendAttach(subscriptionId)
    }
    return {
      subscriptionId,
      detach: () => this.detach(subscriptionId),
    }
  }

  /**
   * Called by the host transport when an attach-protocol frame arrives on
   * the WS. Routes by `subscription_id` and updates `lastAppliedSeq`.
   */
  handleServerFrame(frame: unknown): void {
    if (!isAttachFrame(frame)) return
    if (frame.type === "pong") return

    const sub = this.subs.get(frame.subscription_id)
    if (!sub) {
      // Stray frame for an unknown subscription. Possible races:
      //   - server's reply to an old subscription that we already detached
      //   - concurrent re-attach replaced the sub but server is still
      //     draining the previous attach's response
      // Either way, dropping is safe.
      return
    }

    if (
      (frame.type === "snapshot" || frame.type === "replay") &&
      frame.transcript_seq !== undefined
    ) {
      const seq = frame.transcript_seq
      safeInvoke("onTranscriptSeq", () => sub.handlers.onTranscriptSeq?.(seq))
    }
    switch (frame.type) {
      case "snapshot":
        sub.lastAppliedSeq = frame.event_seq
        safeInvoke("onSnapshot", () =>
          sub.handlers.onSnapshot(frame.snapshot, frame.event_seq)
        )
        break
      case "replay":
        sub.lastAppliedSeq = frame.high_water_seq
        safeInvoke("onReplay", () =>
          sub.handlers.onReplay(frame.events, frame.high_water_seq)
        )
        break
      case "event":
        sub.lastAppliedSeq = frame.envelope.seq
        safeInvoke("onEvent", () => sub.handlers.onEvent(frame.envelope))
        break
      case "detached":
        // Server unilaterally ended the sub. Remove from local map BEFORE
        // calling the user handler so any synchronous re-attach inside the
        // handler observes a clean slate (new subId, no leftover entry).
        this.subs.delete(frame.subscription_id)
        safeInvoke("onDetached", () => sub.handlers.onDetached(frame.reason))
        break
    }
  }

  destroy(): void {
    this.unbindWsReady?.()
    this.unbindWsReady = null
    this.subs.clear()
    // Do NOT send detach frames here — destroy() is called when the
    // transport is going away (logout, remote-workspace switch), so the
    // WS will close anyway and the server cleans up subscribers on close.
  }

  private detach(subscriptionId: string): void {
    if (!this.subs.delete(subscriptionId)) return
    // Best-effort: send detach so the server can free its forwarder task
    // immediately rather than wait for the next event drop. If the WS is
    // closed, the forwarder dies on its own when the broadcast receiver
    // drops at WS-close cleanup.
    if (this.host.isWsOpen()) {
      this.host.sendFrame({
        action: "detach",
        subscription_id: subscriptionId,
      })
    }
  }

  private sendAttach(subscriptionId: string): void {
    const sub = this.subs.get(subscriptionId)
    if (!sub) return
    this.host.sendFrame({
      action: "attach",
      subscription_id: subscriptionId,
      connection_id: sub.connectionId,
      since_seq: sub.lastAppliedSeq,
      // A server answers a client that doesn't say so by telling it to update.
      reads_transcript: true,
    })
  }

  private reattachAll(): void {
    for (const subscriptionId of this.subs.keys()) {
      this.sendAttach(subscriptionId)
    }
  }
}

function isAttachFrame(frame: unknown): frame is ServerAttachFrame {
  if (!frame || typeof frame !== "object") return false
  const type = (frame as { type?: unknown }).type
  return (
    type === "snapshot" ||
    type === "replay" ||
    type === "event" ||
    type === "detached" ||
    type === "pong"
  )
}

function safeInvoke(name: string, fn: () => void): void {
  try {
    fn()
  } catch (err) {
    console.error(`[WebEventStream] ${name} handler threw:`, err)
  }
}
