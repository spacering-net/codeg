import type { EventEnvelope, LiveSessionSnapshot } from "@/lib/types"

export type UnsubscribeFn = () => void

export interface RemoteTransportConfig {
  id: number
  name: string
  baseUrl: string
  token: string
  windowInstanceId: string
  /**
   * The remote server refused the connection's token: a 401 on an HTTP call
   * or on the event socket's handshake. Network failures never call this:
   * the event socket keeps retrying them.
   */
  onUnauthorized?: () => void
}

/**
 * Reasons the server may end an attach subscription unilaterally.
 * Mirrors `DetachReason` in `src-tauri/src/web/ws_attach.rs`.
 */
export type AttachDetachReason =
  | "connection_gone"
  | "lagged"
  | "server_shutdown"

/**
 * Per-subscription callbacks delivered by `EventStream.attach`. Exactly one
 * of `onSnapshot` / `onReplay` fires first (the response to the attach
 * itself), followed by zero or more `onEvent` calls until either the
 * caller invokes `detach()` or the server emits `onDetached`.
 *
 * `eventSeq` / `highWaterSeq` are the high-water mark after the initial
 * frame; subsequent `onEvent` envelopes have `envelope.seq > highWaterSeq`.
 */
export interface AttachHandlers {
  /**
   * The attach was answered (called ahead of `onSnapshot` / `onReplay`): from
   * here on the connection's `agent://event`s after `seq` arrive. Those up to
   * it may never have been sent to this client.
   */
  onTranscriptSeq?(seq: number): void
  onSnapshot(snapshot: LiveSessionSnapshot, eventSeq: number): void
  onReplay(events: EventEnvelope[], highWaterSeq: number): void
  onEvent(envelope: EventEnvelope): void
  onDetached(reason: AttachDetachReason): void
}

export interface AttachOptions {
  /**
   * Last seq the consumer has already applied. Omit for a cold start —
   * server responds with a full snapshot. Provide on reconnect to request
   * a batched replay; server still falls back to snapshot if the gap is
   * too large or the cursor is older than the ring buffer.
   */
  sinceSeq?: number
}

export interface EventStreamSubscription {
  /** Server-assigned subscription id (echoed by every related frame). */
  readonly subscriptionId: string
  /**
   * Cancel this subscription. Idempotent — calling twice is a no-op. Sends
   * a `detach` to the server (best-effort) and frees client-side handlers.
   * After detach, neither `onEvent` nor `onDetached` fires for this sub.
   */
  detach(): void
}

/**
 * Subscribe-with-Snapshot event stream — the channel that replaces the
 * legacy global `acp://event` firehose for clients that opt in. See
 * `.docs/dev-design/2026-05-15-event-stream-protocol.md` for the full
 * design rationale.
 *
 * Implementations are responsible for re-attaching active subscriptions
 * after a reconnect (using each sub's running `lastAppliedSeq` as
 * `sinceSeq`), so consumers don't need to handle reconnect explicitly.
 */
export interface EventStream {
  attach(
    connectionId: string,
    options: AttachOptions,
    handlers: AttachHandlers
  ): EventStreamSubscription
}

export interface CallOptions {
  /**
   * Override the transport's default request timeout. Tauri ignores
   * this (its invoke() has no timeout); WebTransport uses it instead
   * of `WEB_CALL_TIMEOUT_MS` for this single call.
   *
   * Use only when a command has a backend-side deadline (e.g. a
   * 60 s probe) that the default 60 s transport timeout would race
   * with — leaving the user staring at "Request timed out" before the
   * backend can return its own structured error.
   */
  timeoutMs?: number
  /**
   * Cancels the call: WebTransport aborts the request (it rejects with the
   * signal's reason), freeing its connection — a browser has only a few
   * per host, and a long-poll nobody waits for any more would hold one
   * until it answers. The Tauri and remote-desktop transports ignore this
   * (their calls hold no browser connection).
   */
  signal?: AbortSignal
  /**
   * The credential for this one request instead of the browser's own: the
   * shared access token a person typed to confirm an action a device token
   * may not take (`shared_token_required`). Only this request's
   * `Authorization` header carries it; it is never stored. A 401 then is
   * the typed token's, not the session's: the call fails with the detail
   * {@link AUTH_TOKEN_REJECTED_DETAIL} and the session stays as it is.
   * WebTransport only; the Tauri and remote-desktop transports ignore it.
   */
  authToken?: string
  /**
   * The call may be made twice (it reads, or the server knows a repeated one
   * by an id in its arguments), so an answer lost on the way is asked for
   * again until the server gives one: it then fails only by the server's
   * word, never for the network (`ask-until-answered.ts`). `timeoutMs` is
   * what the first ask waits. End it with `signal` once nobody wants the
   * answer. Tauri ignores this: its calls are always answered.
   */
  untilAnswered?: boolean
  /**
   * With `untilAnswered`: no ask goes out after this moment (`Date.now()`).
   * The call then fails as its last ask did, so nobody knows what became of
   * it.
   */
  repeatUntil?: number
}

/** The detail of a call made with {@link CallOptions.authToken} that the
 *  server refused with 401: the typed token is not one it knows. */
export const AUTH_TOKEN_REJECTED_DETAIL = "auth_token_rejected"

export interface Transport {
  /**
   * Invoke a backend command (replaces Tauri's invoke()).
   */
  call<T>(
    command: string,
    args?: Record<string, unknown>,
    options?: CallOptions
  ): Promise<T>

  /**
   * Invoke a backend command whose input is raw bytes, which JSON would
   * triple in size: `body` is sent as it is, the arguments go beside it (the
   * `x-codeg-args` header, `commands::voice::parse_binary_args`). Undefined
   * for a remote-desktop window's transport, whose proxy carries only JSON.
   */
  callBinary?<T>(
    command: string,
    args: Record<string, unknown>,
    body: Uint8Array,
    options?: CallOptions
  ): Promise<T>

  /**
   * Subscribe to a backend event stream (replaces Tauri's listen()).
   * Returns an unsubscribe function.
   */
  subscribe<T>(
    event: string,
    handler: (payload: T) => void
  ): Promise<UnsubscribeFn>

  /**
   * Whether the app is running in a desktop Tauri environment.
   */
  isDesktop(): boolean

  /**
   * Register a callback invoked after a WebSocket-based transport reconnects
   * and the server-side broadcaster receiver is re-subscribed. Used by
   * consumers (e.g. ACP connection store) to recover any events emitted
   * during the disconnect window — the broadcaster drops events when
   * `receiver_count == 0`, so anything fired between `onclose` and the next
   * `__ready__` is lost. Re-fetching backend snapshots is the recovery path.
   *
   * Not fired on a clean initial connect (consumers handle that separately).
   * A transport may notify on its first successful connection if offline
   * startup reads failed and the consumers need to retry hydration.
   * Returns an unsubscribe function. Optional — IPC-only transports (e.g.
   * Tauri) leave this undefined.
   */
  onReconnect?(callback: () => void): UnsubscribeFn
  /** Fires after every server __ready__, including the first after offline startup. */
  onReady?(callback: () => void): UnsubscribeFn

  /**
   * Resolves when the server-side broadcaster receiver is currently
   * subscribed (i.e. the most recent WS connection has received its
   * `__ready__` frame). Callers should await this immediately before
   * invoking HTTP commands that emit events via the WebSocket — without
   * the await, events fired during a WS reconnect window are silently
   * dropped by the broadcaster's `receiver_count == 0` guard.
   *
   * Bounded by a transport-internal timeout; falls through (resolves)
   * rather than rejecting to avoid permanent UI hang. Optional — IPC-only
   * transports leave this undefined (no disconnect window to guard).
   */
  waitForReady?(): Promise<void>

  /**
   * Per-connection event stream (Subscribe-with-Snapshot). Returns
   * `undefined` for transports that don't yet support the attach protocol —
   * callers fall back to the legacy `subscribe()` channel. Implementations
   * are stateful: the same EventStream instance handles re-attach on
   * reconnect transparently to the caller.
   */
  eventStream?(): EventStream

  destroy?(): void
}
