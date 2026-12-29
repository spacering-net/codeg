import { BINARY_ARGS_HEADER, WS_READY_CHANNEL } from "./constants"
import type { AttachTransportHost } from "./web-event-stream"
import { WebEventStream } from "./web-event-stream"
import type { AppCommandError } from "../types"
import {
  AUTH_TOKEN_REJECTED_DETAIL,
  type CallOptions,
  type EventStream,
  type Transport,
  type UnsubscribeFn,
} from "./types"
import { buildCodegWebSocketProtocols } from "./ws-auth"
import { parseJsonOrThrow } from "../json-parse-error"
import { connectRelayShell, isRelayEmbedded } from "../relay/embedded"
import { reopenNativeRoute, subscribeNativeEvents } from "../native-shell"
import { isNativeShell } from "./detect"
import { isBackgroundCall, startUpHold, startUpSettled } from "./start-up-lane"
import { askUntilAnswered, type AskedLink } from "./ask-until-answered"
import { shellHttp, shellHttpLink, wantsShellHttp } from "../relay/shell-http"
import { ShellWebSocket } from "../relay/shell-websocket"
import {
  codegAuthHeaders,
  getCodegToken,
  hasCodegCredentials,
  pendingDeviceTokenExchange,
  probeProxyAuthentication,
  unauthorizedSource,
  type UnauthorizedSource,
} from "./web-auth"

// 60s covers the worst-case ACP probe path: some agents (Gemini in
// particular) burn 8–10s on the Initialize handshake before session/new
// can even start. The backend probe timeout in `ConnectionManager::
// probe_agent_options` is 60s, so the transport-level cap must be at
// least that high — otherwise the UI aborts with "Request timed out"
// while the backend is still holding a live probe process.
const WEB_CALL_TIMEOUT_MS = 60_000
// Every call says how long it is allowed. The relay Shell's service worker
// waits that long (plus a margin) for the Host's answer instead of its own
// 60 s default, so a long call is ended by this transport's timeout and not
// cut off underneath it. Other servers ignore the header; the Host's relay
// bridge passes `x-codeg-*` headers through.
export const CALL_TIMEOUT_HEADER = "x-codeg-timeout-ms"
// Upper bound on how long `subscribe()` will wait for the server `__ready__`
// frame. Generous enough to cover slow local servers and remote round-trips
// (typical: <100ms local, <1s WAN), but bounded so an older server (no
// `__ready__` support), a hung backend task, or a buffering proxy can't
// permanently lock the UI. On timeout we proceed without confirmation — the
// pre-fix race window reopens, but the UI stays responsive.
const READY_TIMEOUT_MS = 5_000
// Exponential backoff bounds, in milliseconds: 1s → 2s → 4s → … capped at
// 32s. Cap matches the Rust-side WS_BACKOFF_MAX_SECS. We never stop retrying:
// a dropped WS is treated as a transient connectivity problem (server
// restart, network blip, laptop sleep), surfaced via the reconnect dialog,
// not as a reason to discard the token and bounce to /login.
const WS_BACKOFF_INITIAL_MS = 1_000
const WS_BACKOFF_MAX_MS = 32_000
// While somebody is looking at the page the link is back soon after the
// server is: a probe is one small request.
const WS_BACKOFF_WATCHED_MAX_MS = 8_000
// Upper bound on the `/api/health` probe that classifies a dropped WS. The
// browser's native WebSocket can't read the HTTP status of a rejected
// handshake (onclose only reports code 1006), so we can't tell "token
// rejected" from "server unreachable" off the socket alone. An authenticated
// probe disambiguates: 200 = token valid + server up (reconnect),
// 401 = token rejected (session expired), network error / timeout = server
// unreachable (keep retrying). Bounded so a SYN black-hole (dead server still
// completing the TCP handshake) can't hang the "Reconnect now" button. A new
// connection takes several round trips: each probe in a row that runs out of
// time gives the next one twice as long, or a slow network would never be
// waited for long enough.
const HEALTH_PROBE_TIMEOUT_MS = 8_000
const HEALTH_PROBE_LONGEST_MS = 20_000
// The same for a socket, from being opened to its `__ready__`: the browser
// sets no limit of its own that would notice a handshake lost on the way.
const HANDSHAKE_WAIT_MS = 20_000
const HANDSHAKE_LONGEST_MS = 60_000
// The app's loopback proxy says why it could not pass a request on to the
// computer (`codeg-mobile-core`'s `proxy/forward.rs`), on a 502 of its own.
const NATIVE_ERROR_HEADER = "x-codeg-native-error"
// And that the request never left the phone. Without it the computer may
// have done what it was asked, only its answer was lost.
const NATIVE_UNSENT_HEADER = "x-codeg-native-unsent"
// Of those, the ones trying again does not help: the computer no longer
// takes this phone.
const NATIVE_REFUSALS: ReadonlySet<string> = new Set([
  "revoked",
  "unauthorized",
])
// A link that went quiet without closing (the phone left its Wi-Fi, the
// computer went to sleep) is noticed by asking: the server answers a `ping`
// frame at once. Asked this often while the page is visible, and right away
// when something suggests it (back in the foreground, the network changed).
const HEARTBEAT_INTERVAL_MS = 20_000
const HEARTBEAT_WAIT_MS = 8_000
const SUSPECT_WAIT_MS = 2_500
// But never less than this many of the link's own round trips: a slow link is
// not a dead one, and its first packet after a pause may be lost.
const ALIVE_ROUND_TRIPS = 3
// Nor longer than this: a round trip measured across a suspended page would
// have a dead socket waited for all the longer.
const ALIVE_LONGEST_MS = 20_000
// How many round trips a socket takes to open (TCP, TLS, the upgrade): the
// first estimate, until a `ping` was answered.
const HANDSHAKE_ROUND_TRIPS = 3
// A timer later than this ran while the page was suspended: what it waited
// for may only now be coming in.
const TIMER_SLACK_MS = 2_000
// An attempt this young is left alone by what asks for a new one by itself
// (several such signs come at once when an app is brought back).
const FRESH_ATTEMPT_MS = 1_500
// `WebSocket.OPEN`, without reaching for the global: the socket may be one the
// relay Shell carries, and the value is fixed by the standard.
const WS_OPEN = 1

/**
 * The part of a WebSocket this transport uses. A browser `WebSocket` is one;
 * so is the relay Shell's `ShellWebSocket`, which stands in for it when the
 * app runs inside the Shell.
 */
export interface TransportWebSocket {
  readonly readyState: number
  onopen: ((event: Event) => void) | null
  onmessage: ((event: MessageEvent) => void) | null
  onclose: ((event: CloseEvent) => void) | null
  onerror: ((event: Event) => void) | null
  send(data: string): void
  close(code?: number, reason?: string): void
}

export type WebSocketFactory = (
  url: string,
  protocols: string[]
) => TransportWebSocket

/** A browser WebSocket, or the Shell's inside a relay Shell. */
export const defaultWebSocketFactory: WebSocketFactory = (url, protocols) =>
  isRelayEmbedded()
    ? new ShellWebSocket(url, protocols)
    : new WebSocket(url, protocols)

// Connection health of the web transport, surfaced to React via
// `subscribeConnection`/`getConnectionSnapshot` so a single global dialog can
// reflect it. Distinct from the per-ACP-agent `ConnectionStatus` — this is
// the browser↔server transport link, not an agent session.
// "proxyUnauthorized" is a 401 that did not come from Codeg: the session of a
// proxy in front of it expired while the Codeg token is still good.
export type WebConnState =
  | "connected"
  | "reconnecting"
  | "unauthorized"
  | "proxyUnauthorized"

/** What there is to say about the link, for what shows it. */
export interface WebLink {
  state: WebConnState
  /** The link has been ready since the page loaded: what is on screen came
   *  over it. False on a page that started from what it had kept. */
  everReady: boolean
  /** The first socket is being opened. */
  opening: boolean
  /** An attempt is under way right now (rather than waited for). */
  trying: boolean
  /** Why the last attempt failed, where the mobile app said
   *  (`host_offline`, `unreachable`, `revoked`…). */
  reason: string | null
}

export const INITIAL_WEB_LINK: WebLink = Object.freeze({
  state: "connected",
  everReady: false,
  opening: false,
  trying: false,
  reason: null,
})

interface WebEvent {
  channel: string
  payload: unknown
}

const getToken = getCodegToken

/** The answer to a call. */
interface Answer {
  res: Response
  /** The body, of one that succeeded. */
  text: string
  /** The error it carries as JSON, of one that did not. */
  error: unknown
}

/** A call that ran out of time. The name tells it from a refusal: the server
 *  may have done what it was asked. */
function timedOut(): Error {
  const error = new Error("Request timed out")
  error.name = "TimeoutError"
  return error
}

/** What a proxy, a tunnel or a gateway says when it got no answer itself. */
const NO_ANSWER_STATUS = /^HTTP (?:50[234]|52\d|530)$/

/** Whether a call failed without an answer from the server: the request or
 *  its answer was lost, and nobody knows which. */
function isUnanswered(error: unknown): boolean {
  // What `fetch`, and reading a body, fail with when the network does.
  if (error instanceof TypeError) return true
  if (error instanceof Error) return error.name === "TimeoutError"
  const { code, message } = (error ?? {}) as Partial<AppCommandError>
  return code === "network_error" && NO_ANSWER_STATUS.test(message ?? "")
}

/** The whole body, telling of every piece that comes in. */
async function readBody(res: Response, onPiece: () => void): Promise<string> {
  const reader = res.body?.getReader()
  if (!reader) return res.text()
  const decoder = new TextDecoder()
  let text = ""
  for (;;) {
    const { done, value } = await reader.read()
    if (done) return text + decoder.decode()
    onPiece()
    text += decoder.decode(value, { stream: true })
  }
}

export class WebTransport implements Transport {
  private ws: TransportWebSocket | null = null
  private readonly createWebSocket: WebSocketFactory
  private handlers = new Map<string, Set<(payload: unknown) => void>>()
  private baseUrl: string
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null
  private wsFailCount = 0
  private readyPromise!: Promise<void>
  private readyResolve!: () => void
  // Tracks whether `__ready__` has ever arrived on this transport instance.
  // The first arrival is the initial connect; subsequent arrivals are
  // reconnects (after `onclose` reset the promise). Reconnect callbacks
  // run only on subsequent arrivals so consumers can refresh state that
  // may have desynced during the disconnect window.
  private hasReadiedOnce = false
  private reconnectCallbacks = new Set<() => void>()
  private readyCallbacks = new Set<() => void>()
  // Latched in `destroy()`. The async `onclose` fired by `ws.close()` inside
  // `destroy()`/`teardownWs()` would otherwise flip the state machine to
  // "reconnecting" and schedule a fresh backoff on a transport the caller
  // already let go of. Guard `onclose` (and the probe/backoff helpers) to
  // short-circuit once destroyed.
  private destroyed = false
  // Attach-protocol plumbing. The EventStream is created lazily on first
  // call to `eventStream()`; it lives for the entire transport lifetime and
  // re-attaches its subscriptions on every WS-ready transition.
  private wsOpen = false
  private wsReadyCallbacks = new Set<() => void>()
  private eventStreamInstance: WebEventStream | null = null
  // Connection-health state machine. Starts "connected" so SSR/first paint
  // never flashes the dialog; the first real transition comes from `onclose`
  // (→ reconnecting) or a 401 (→ unauthorized). `connListeners` are React
  // `useSyncExternalStore` subscribers notified on every state change.
  private link: WebLink = INITIAL_WEB_LINK
  private connListeners = new Set<() => void>()
  // When the attempt under way began (`Date.now()`).
  private attemptAt = 0
  // The next attempt first asks the mobile app to look for the computer
  // again (its tunnel may be a dead one, its route may no longer be there).
  private lookAgain = false
  // The first attempts failed: what was asked meanwhile may have been lost.
  private startFailed = false
  // Those waiting for the first `__ready__` (see `call`).
  private firstReadyWaiters = new Set<() => void>()
  // Frames received, and the timers asking whether the link is alive.
  private framesSeen = 0
  private heartbeat: ReturnType<typeof setInterval> | null = null
  private aliveTimer: ReturnType<typeof setTimeout> | null = null
  // How long the link takes to answer, and when the `ping` out was sent.
  private roundTripMs = 0
  private pingedAt: number | null = null
  // The limit on a socket's handshake, and how many handshakes and probes in
  // a row ran out of time (each gets longer).
  private handshakeTimer: ReturnType<typeof setTimeout> | null = null
  private slowHandshakes = 0
  private slowProbes = 0
  // Invalidates an in-flight probe whose result must be ignored because the
  // machine moved on while it was awaiting (a definitive 401 → unauthorized,
  // or teardown). `probeEpoch` is captured when a probe starts and re-checked
  // after every await; `probeController` lets us abort the fetch outright so
  // a late 200 can't reopen the socket behind the session-expired dialog.
  private probeEpoch = 0
  private probeController: AbortController | null = null
  // Asking the server whether a proxy in front of it admits this browser
  // without a token (see `discoverProxyAuth`): the request in flight, the retry
  // while the server cannot be reached, how many tries that took, and whether
  // the server already said no.
  private proxyDiscovery: Promise<void> | null = null
  private proxyDiscoveryTimer: ReturnType<typeof setTimeout> | null = null
  private proxyDiscoveryAttempts = 0
  private proxyDiscoveryRefused = false
  // Inside the relay Shell: whether this transport listens for the Shell's
  // "tunnel ready" (asked once, again after a failed handshake), and how to
  // stop listening.
  private shellTunnelListening = false
  private shellTunnelOff: (() => void) | null = null
  // Inside the Codeg mobile app: how to stop listening to its events.
  private nativeEventsOff: (() => void) | null = null
  // What a call asked until it is answered goes by.
  private readonly askedLink: AskedLink = {
    onReconnect: (callback) => this.onReconnect(callback),
    isUnanswered,
    isClosed: () => this.destroyed,
  }

  constructor(
    baseUrl: string,
    createWebSocket: WebSocketFactory = defaultWebSocketFactory
  ) {
    this.baseUrl = baseUrl
    this.createWebSocket = createWebSocket
    this.resetReady()
  }

  private resetReady() {
    this.readyPromise = new Promise<void>((resolve) => {
      this.readyResolve = resolve
    })
  }

  // Bounded wait on `readyPromise`. If `__ready__` does not arrive within
  // `READY_TIMEOUT_MS`, log a warning and fall through — degrades to the
  // pre-handshake behavior instead of hanging the UI forever.
  //
  // Public so callers (e.g. `acp_connect` in the ACP context) can gate
  // HTTP commands on WS readiness, not just the initial `subscribe()`.
  // The `subscribe()`-only gate covers the initial-connect race but
  // leaves a window where `acp_connect` fired during a mid-session
  // reconnect would still race the broadcaster's `receiver_count == 0`
  // guard. Awaiting this directly before such HTTP calls closes that gap.
  async waitForReady(): Promise<void> {
    // The socket opens only once a device token exchange settles
    // (`connectWs`), which can take longer than the bound itself: the clock
    // starts after it.
    const exchange = pendingDeviceTokenExchange()
    if (exchange) await exchange
    let timeoutId: ReturnType<typeof setTimeout> | undefined
    const timeoutPromise = new Promise<"timeout">((resolve) => {
      timeoutId = setTimeout(() => resolve("timeout"), READY_TIMEOUT_MS)
    })
    const result = await Promise.race([
      this.readyPromise.then(() => "ready" as const),
      timeoutPromise,
    ])
    if (timeoutId !== undefined) clearTimeout(timeoutId)
    if (result === "timeout") {
      console.warn(
        `[WebTransport] WS __ready__ frame did not arrive within ${READY_TIMEOUT_MS}ms; ` +
          "proceeding without server-side subscribe confirmation (initial-connect race may reopen)."
      )
    }
  }

  call<T>(
    command: string,
    args?: Record<string, unknown>,
    options?: CallOptions
  ): Promise<T> {
    if (!options?.untilAnswered) {
      return this.exchange(command, args, undefined, options)
    }
    return askUntilAnswered(
      (each) => this.exchange<T>(command, args, undefined, each),
      this.askedLink,
      { ...options, timeoutMs: options.timeoutMs ?? WEB_CALL_TIMEOUT_MS }
    )
  }

  callBinary<T>(
    command: string,
    args: Record<string, unknown>,
    body: Uint8Array,
    options?: CallOptions
  ): Promise<T> {
    return this.exchange(command, args, body, options)
  }

  /** One call. `binary`: the body, with the arguments in a header; without
   *  it the arguments are the (JSON) body. */
  private async exchange<T>(
    command: string,
    args: Record<string, unknown> | undefined,
    binary: Uint8Array | undefined,
    options: CallOptions | undefined
  ): Promise<T> {
    // Cancelled before it was sent: nothing is sent.
    const cancel = options?.signal
    if (cancel?.aborted) {
      throw cancel.reason ?? new DOMException("Aborted", "AbortError")
    }
    // A token typed to confirm this one call, else the browser's own.
    const override = options?.authToken
    // While the phone UI starts, what its list needs goes first.
    const hold = startUpHold(command)
    if (hold) await hold
    let answer: Answer
    try {
      answer = await this.request(command, args, binary, options)
    } finally {
      startUpSettled(command)
    }
    const { res } = answer
    const refusal =
      res.status === 502 ? res.headers.get(NATIVE_ERROR_HEADER) : null
    if (refusal !== null && NATIVE_REFUSALS.has(refusal)) {
      this.markUnauthorized("codeg", refusal)
      throw new Error("Unauthorized")
    }
    if (res.status === 401 && override !== undefined) {
      // The typed token was refused, not this browser's sign-in: say so to
      // the caller and leave the session alone.
      const error: AppCommandError = {
        code: "authentication_failed",
        message: "The access token was not accepted",
        detail: AUTH_TOKEN_REJECTED_DETAIL,
      }
      throw error
    }
    if (res.status === 401) {
      // Definitive auth failure. Surface the unified unauthorized dialog
      // rather than an abrupt redirect — a hard `location.href` here would
      // fight a reconnect dialog that may already be on screen. The user
      // re-authenticates from the dialog's "Go to login" action, or reloads
      // when the 401 came from a proxy in front of Codeg.
      this.markUnauthorized(
        unauthorizedSource(res.headers.get("www-authenticate"))
      )
      throw new Error("Unauthorized")
    }
    if (!res.ok) {
      throw (
        answer.error ?? {
          code: "network_error",
          message: `HTTP ${res.status}`,
        }
      )
    }
    // The body was read as text and is parsed here rather than by calling
    // `res.json()`. Identical on the happy path, but a truncated or malformed
    // body otherwise throws a bare engine message — `Unterminated string in
    // JSON at position 80865` — that names neither the endpoint nor anything
    // else a user could report. Exactly that error was reported against the
    // Agents settings page (#736) and could not be traced to a source.
    return parseJsonOrThrow<T>(answer.text, `API ${command}`)
  }

  /**
   * Sends a call. A page of the mobile app can be up before its computer is
   * reached (the app keeps the page): what it asks as it starts waits for
   * the link then, instead of failing and leaving the page half loaded.
   * Only until the first `__ready__`, and only for a request the app says
   * it did not send: one that may have got to the computer is not repeated.
   */
  private async request(
    command: string,
    args: Record<string, unknown> | undefined,
    binary: Uint8Array | undefined,
    options: CallOptions | undefined
  ): Promise<Answer> {
    for (;;) {
      const early = isNativeShell() && !this.link.everReady && !this.destroyed
      const answer = await this.send(command, args, binary, options)
      const { res } = answer
      const unsent =
        res.status === 502 && res.headers.get(NATIVE_UNSENT_HEADER) !== null
      if (!early || !unsent) return answer
      const reason = res.headers.get(NATIVE_ERROR_HEADER)
      if (reason !== null && NATIVE_REFUSALS.has(reason)) return answer
      await this.firstReady(options?.signal)
    }
  }

  /** Resolves with the first `__ready__` (at once when it was), or when the
   *  transport is let go of; rejects when `signal` is aborted. */
  private firstReady(signal: AbortSignal | undefined): Promise<void> {
    if (this.link.everReady || this.destroyed) return Promise.resolve()
    if (!this.ws && !this.reconnectTimer && !this.probeController) {
      this.connectWs()
    }
    return new Promise((resolve, reject) => {
      const done = () => {
        this.firstReadyWaiters.delete(done)
        signal?.removeEventListener("abort", onAbort)
        resolve()
      }
      const onAbort = () => {
        this.firstReadyWaiters.delete(done)
        reject(signal?.reason ?? new DOMException("Aborted", "AbortError"))
      }
      this.firstReadyWaiters.add(done)
      signal?.addEventListener("abort", onAbort, { once: true })
    })
  }

  private async send(
    command: string,
    args: Record<string, unknown> | undefined,
    binary: Uint8Array | undefined,
    options: CallOptions | undefined
  ): Promise<Answer> {
    const cancel = options?.signal
    // Cancelled while it waited its turn.
    if (cancel?.aborted) {
      throw cancel.reason ?? new DOMException("Aborted", "AbortError")
    }
    const token = options?.authToken ?? getToken()
    const controller = new AbortController()
    // Per-call override beats the transport-wide default. Used for
    // commands whose backend handler has its own long deadline that
    // would otherwise race with `WEB_CALL_TIMEOUT_MS` and surface
    // "Request timed out" before the backend can return a structured
    // error. See `describeAgentOptions` in `lib/api.ts`.
    const effectiveTimeoutMs = options?.timeoutMs ?? WEB_CALL_TIMEOUT_MS
    let timeout: number | undefined
    const allowMore = () => {
      window.clearTimeout(timeout)
      timeout = window.setTimeout(() => controller.abort(), effectiveTimeoutMs)
    }
    allowMore()
    // The caller's cancel aborts the same request.
    const onCancel = () => controller.abort()
    cancel?.addEventListener("abort", onCancel, { once: true })
    const headers: Record<string, string> = {
      "Content-Type": binary ? "application/octet-stream" : "application/json",
      ...codegAuthHeaders(token),
      [CALL_TIMEOUT_HEADER]: String(effectiveTimeoutMs),
    }
    const json = JSON.stringify(args ?? {})
    if (binary) headers[BINARY_ARGS_HEADER] = encodeURIComponent(json)
    try {
      // Inside the relay Shell a call that may outlast what a browser lets
      // its service worker hold goes over the Shell's port, if the Shell
      // can carry it (`shell-http.ts`; JSON only).
      const shell =
        !binary && wantsShellHttp(effectiveTimeoutMs)
          ? await shellHttpLink()
          : null
      const res = shell
        ? await shellHttp(shell, {
            method: "POST",
            path: `/api/${command}`,
            headers: Object.entries(headers),
            body: json,
            signal: controller.signal,
          })
        : await fetch(`${this.baseUrl}/api/${command}`, {
            method: "POST",
            headers,
            body: binary ? (binary as BodyInit) : json,
            signal: controller.signal,
            priority: isBackgroundCall(command) ? "low" : undefined,
          })
      if (!res.ok) {
        // Without JSON it is not the server's own word (a proxy's page).
        const error: unknown = await res.json().catch(() => null)
        return { res, text: "", error }
      }
      // A body that keeps coming in has all the time it takes, on however
      // slow a network. One that stopped is as lost as an answer that never
      // began.
      return { res, text: await readBody(res, allowMore), error: null }
    } catch (err) {
      if (cancel?.aborted) {
        throw cancel.reason ?? new DOMException("Aborted", "AbortError")
      }
      if (
        controller.signal.aborted ||
        (err instanceof DOMException && err.name === "AbortError")
      ) {
        throw timedOut()
      }
      throw err
    } finally {
      window.clearTimeout(timeout)
      cancel?.removeEventListener("abort", onCancel)
    }
  }

  async subscribe<T>(
    event: string,
    handler: (payload: T) => void
  ): Promise<UnsubscribeFn> {
    if (!this.handlers.has(event)) {
      this.handlers.set(event, new Set())
    }
    const wrappedHandler = handler as (payload: unknown) => void
    this.handlers.get(event)!.add(wrappedHandler)

    // If WS is not connected but we now have credentials, connect. With none,
    // ask the server whether a proxy in front of it admits this browser.
    if (!this.ws) {
      if (hasCodegCredentials()) this.connectWs()
      else await this.discoverProxyAuth()
    }

    // Gate on the server-side broadcaster receiver actually being subscribed.
    // The backend WS handler sends a `__ready__` frame after subscribing, so
    // any event emitted past this await is guaranteed to reach a receiver.
    // Without this, events fired before the server-side subscribe (e.g. the
    // ACP `Connected` event after a fast Initialize) are silently dropped
    // because the broadcaster skips `send` when receiver_count == 0, leaving
    // the UI permanently stuck on "正在连接".
    if (hasCodegCredentials()) {
      await this.waitForReady()
    }

    return () => {
      this.handlers.get(event)?.delete(wrappedHandler)
    }
  }

  isDesktop(): boolean {
    return false
  }

  onReconnect(callback: () => void): UnsubscribeFn {
    this.reconnectCallbacks.add(callback)
    return () => {
      this.reconnectCallbacks.delete(callback)
    }
  }

  onReady(callback: () => void): UnsubscribeFn {
    this.readyCallbacks.add(callback)
    return () => {
      this.readyCallbacks.delete(callback)
    }
  }

  // ── Connection-health surface (consumed by the reconnect dialog) ─────────

  /** Current transport health. */
  getConnectionSnapshot(): WebConnState {
    return this.link.state
  }

  /** The same with what there is to say about it (the global notice). The
   *  same object until something in it changes. */
  getLinkSnapshot(): WebLink {
    return this.link
  }

  /** Subscribe to health changes (React `useSyncExternalStore`). */
  subscribeConnection(callback: () => void): UnsubscribeFn {
    this.connListeners.add(callback)
    return () => {
      this.connListeners.delete(callback)
    }
  }

  /**
   * Manual "Reconnect now": cancel any pending backoff, drop the stale
   * socket, reset the backoff counter so the next cadence starts short, and
   * fire an immediate health probe. Safe to call from any state.
   */
  reconnectNow(): void {
    if (this.destroyed) return
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
    // One already under way may be waiting on what is gone (a request on a
    // network the phone has left): it is dropped for a new one.
    this.invalidateProbe()
    this.teardownWs()
    this.wsFailCount = 0
    this.setConnState("reconnecting")
    void this.probeHealth()
  }

  /** The person asked to try again. */
  retryNow(): void {
    this.lookAgain = true
    this.reconnectNow()
  }

  /**
   * Something suggests the link may have gone, or may be back (the page is
   * visible again, the network changed): an open one is asked whether it is
   * alive, one waiting for its next attempt makes it now.
   */
  nudge(): void {
    if (this.destroyed) return
    const { state } = this.link
    if (state === "unauthorized" || state === "proxyUnauthorized") return
    if (this.ws && this.ws.readyState === WS_OPEN) {
      this.checkAlive(SUSPECT_WAIT_MS)
      return
    }
    if (state !== "reconnecting" && !this.ws) return
    if (this.link.trying && Date.now() - this.attemptAt < FRESH_ATTEMPT_MS) {
      return
    }
    this.reconnectNow()
  }

  /** Asks the server for a sign of life; without any frame for `waitMs`
   *  (longer on a slow link) the socket is given up and a new one made. */
  private checkAlive(waitMs: number): void {
    if (this.aliveTimer) return
    const ws = this.ws
    if (!ws || !this.sendWsFrame({ action: "ping" })) return
    const seen = this.framesSeen
    const asked = Date.now()
    this.pingedAt ??= asked
    const wait = Math.min(
      Math.max(waitMs, this.roundTripMs * ALIVE_ROUND_TRIPS),
      ALIVE_LONGEST_MS
    )
    this.aliveTimer = setTimeout(() => {
      this.aliveTimer = null
      if (this.ws !== ws || this.framesSeen !== seen) return
      if (Date.now() - asked > wait + TIMER_SLACK_MS) {
        this.checkAlive(waitMs)
        return
      }
      this.resetReady()
      this.lookAgain = true
      this.reconnectNow()
    }, wait)
  }

  /** A `ping` was answered. A link that was slow a moment ago may be again:
   *  the estimate falls slowly. */
  private onPong(): void {
    if (this.pingedAt === null) return
    this.roundTripMs = Math.max(
      Date.now() - this.pingedAt,
      this.roundTripMs / 2
    )
    this.pingedAt = null
  }

  private startHeartbeat(): void {
    if (this.heartbeat) return
    this.heartbeat = setInterval(() => {
      if (document.visibilityState === "visible") {
        this.checkAlive(HEARTBEAT_WAIT_MS)
      }
    }, HEARTBEAT_INTERVAL_MS)
  }

  private stopHeartbeat(): void {
    if (this.heartbeat) clearInterval(this.heartbeat)
    if (this.aliveTimer) clearTimeout(this.aliveTimer)
    this.heartbeat = null
    this.aliveTimer = null
    this.pingedAt = null
  }

  private stopHandshakeTimer(): void {
    if (this.handshakeTimer) clearTimeout(this.handshakeTimer)
    this.handshakeTimer = null
  }

  /**
   * Enter the unauthorized state: a definitive 401 was observed (token
   * rejected, or a proxy's session expired). Stop reconnecting and let the
   * dialog prompt re-login. Does NOT clear the token — that happens when the
   * user acts on "Go to login" — so a spuriously-cached 401 can't silently
   * wipe a still-valid session.
   */
  markUnauthorized(
    source: UnauthorizedSource = "codeg",
    reason: string | null = null
  ): void {
    if (this.destroyed) return
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
    // Invalidate any in-flight probe so its delayed completion can't reopen
    // the socket or re-arm the backoff behind the session-expired dialog.
    this.invalidateProbe()
    this.teardownWs()
    this.updateLink({
      state: source === "proxy" ? "proxyUnauthorized" : "unauthorized",
      opening: false,
      trying: false,
      reason,
    })
  }

  // Bump the epoch (so a pending probe's post-await guard bails) and abort its
  // fetch. Called whenever the machine transitions out from under a live probe.
  private invalidateProbe() {
    this.probeEpoch++
    this.probeController?.abort()
    this.probeController = null
  }

  private setConnState(state: WebConnState) {
    this.updateLink({ state })
  }

  private updateLink(patch: Partial<WebLink>) {
    const next = { ...this.link, ...patch }
    if (
      next.state === this.link.state &&
      next.everReady === this.link.everReady &&
      next.opening === this.link.opening &&
      next.trying === this.link.trying &&
      next.reason === this.link.reason
    ) {
      return
    }
    this.link = next
    for (const cb of this.connListeners) {
      try {
        cb()
      } catch (err) {
        console.error("[WebTransport] connection listener threw:", err)
      }
    }
  }

  eventStream(): EventStream {
    if (!this.eventStreamInstance) {
      const host: AttachTransportHost = {
        isWsOpen: () => this.wsOpen,
        sendFrame: (frame) => this.sendWsFrame(frame),
        onWsReady: (callback) => {
          this.wsReadyCallbacks.add(callback)
          return () => {
            this.wsReadyCallbacks.delete(callback)
          }
        },
      }
      this.eventStreamInstance = new WebEventStream(host)
      // If credentials are present but the WS hasn't been opened yet (no legacy
      // subscribe has run), trigger the connect now so attach frames sent
      // by the consumer have a place to land. With none, ask the server
      // whether a proxy in front of it admits this browser.
      if (!this.ws) {
        if (hasCodegCredentials()) this.connectWs()
        else void this.discoverProxyAuth()
      }
    }
    return this.eventStreamInstance
  }

  // Signed in through a proxy, a browser that opens the workspace directly (a
  // bookmark, a restored tab, or the root page could not reach the server)
  // holds neither a token nor the proxy mark, and its HTTP calls succeed
  // without either, so nothing else would ever open the event socket. Only the
  // server can tell, so it is asked when a consumer needs the socket. A refusal
  // ends the matter without touching the connection state: the token flow
  // surfaces its own 401s, and on the login page there is nothing to reconnect.
  // An unreachable server is asked again on the reconnect backoff, quietly for
  // the same reason.
  private discoverProxyAuth(): Promise<void> {
    if (
      this.destroyed ||
      this.proxyDiscoveryRefused ||
      this.proxyDiscoveryTimer
    ) {
      return this.proxyDiscovery ?? Promise.resolve()
    }
    this.proxyDiscovery ??= probeProxyAuthentication().then((result) => {
      this.proxyDiscovery = null
      if (this.destroyed) return
      if (result === "proxy") {
        if (!this.ws) this.connectWs()
        return
      }
      if (result === "unauthorized") {
        this.proxyDiscoveryRefused = true
        return
      }
      const shift = Math.min(this.proxyDiscoveryAttempts++, 8)
      this.proxyDiscoveryTimer = setTimeout(
        () => {
          this.proxyDiscoveryTimer = null
          if (this.ws) return
          if (hasCodegCredentials()) this.connectWs()
          else void this.discoverProxyAuth()
        },
        Math.min(WS_BACKOFF_INITIAL_MS << shift, WS_BACKOFF_MAX_MS)
      )
    })
    return this.proxyDiscovery
  }

  private sendWsFrame(frame: object): boolean {
    if (!this.ws || this.ws.readyState !== WS_OPEN) return false
    try {
      this.ws.send(JSON.stringify(frame))
      return true
    } catch (err) {
      console.warn("[WebTransport] sendWsFrame failed:", err)
      return false
    }
  }

  // Inside the relay Shell, the Shell says when its tunnel is back. The socket
  // it carried was closed when the tunnel dropped and is waiting out its
  // backoff (up to WS_BACKOFF_MAX_MS); there is no reason to wait any more.
  private listenForShellTunnel(): void {
    if (this.shellTunnelListening || this.destroyed || !isRelayEmbedded()) {
      return
    }
    this.shellTunnelListening = true
    connectRelayShell().then(
      (link) => {
        if (this.destroyed) return
        this.shellTunnelOff = link.onTunnelReady(() =>
          this.onShellTunnelReady()
        )
      },
      () => {
        // Asked again on the next connect.
        this.shellTunnelListening = false
      }
    )
  }

  private onShellTunnelReady(): void {
    // Only a link that is down and between attempts: an open or opening
    // socket needs nothing, and a session-expired dialog stays.
    if (this.destroyed || this.ws || this.link.state !== "reconnecting") return
    this.reconnectNow()
  }

  // Inside the Codeg mobile app, the app says when it is back in the
  // foreground (its sockets may have gone meanwhile) and when its way to the
  // computer is there again. The reconnect's `__ready__` refetches what was
  // missed (`onReconnect`).
  private listenForNativeShell(): void {
    if (this.nativeEventsOff || this.destroyed || !isNativeShell()) return
    this.nativeEventsOff = subscribeNativeEvents(() => this.nudge())
  }

  // Returns false when there are no credentials to connect with (caller decides how to
  // surface that — probeHealth treats it as unauthorized rather than a silent
  // dead-end). Returns true once a socket has been created.
  private connectWs(): boolean {
    if (!hasCodegCredentials()) return false
    // A browser still holding the shared access token exchanges it for its own
    // device token first (`web-auth.ts`): the server ties each socket to the
    // device that opened it.
    const exchange = pendingDeviceTokenExchange()
    if (exchange) {
      void exchange.then(() => {
        if (!this.destroyed && !this.ws) this.connectWs()
      })
      return true
    }
    // Empty when a proxy signed this browser in: the socket then carries only
    // the event protocol, and the proxy's assertion rides on the upgrade.
    const token = getToken()

    // Drop any lingering socket before opening a new one. teardownWs detaches
    // handlers first, so the old socket's async onclose can't fire after we've
    // moved on and corrupt the state machine / schedule a duplicate backoff.
    this.teardownWs()
    this.listenForShellTunnel()
    this.listenForNativeShell()

    // Inside the relay Shell only the path and query reach the Host; the
    // origin is the relay's.
    const wsUrl = this.baseUrl.replace(/^http/, "ws") + "/ws/events"
    this.ws = this.createWebSocket(wsUrl, buildCodegWebSocketProtocols(token))
    this.attemptAt = Date.now()
    this.updateLink({ opening: !this.link.everReady, trying: true })
    const seen = this.framesSeen
    this.handshakeTimer = setTimeout(
      () => {
        this.handshakeTimer = null
        if (this.framesSeen !== seen) return
        this.slowHandshakes++
        this.lookAgain = true
        this.teardownWs()
        this.onSocketLost()
      },
      Math.min(
        HANDSHAKE_WAIT_MS * 2 ** this.slowHandshakes,
        HANDSHAKE_LONGEST_MS
      )
    )

    this.ws.onopen = () => {
      this.wsOpen = true
      // NB: connection health is NOT flipped to "connected" here. `onopen`
      // only means the socket is physically up; the application-level
      // "ready" signal is the server's `__ready__` frame (see onmessage),
      // which is also where `reconnectCallbacks` fire to re-sync state. We
      // reset `wsFailCount` and clear the dialog there so "reconnected" and
      // "data refreshed" land together — not in the sub-second gap between
      // socket-open and the ready frame.
      // Notify the EventStream so it can re-issue attach frames for any
      // active subscriptions. Fires on initial connect AND every reconnect;
      // the EventStream uses each sub's running `lastAppliedSeq` so the
      // server can pick replay vs. snapshot. Errors in callbacks must not
      // break sibling callbacks.
      for (const cb of this.wsReadyCallbacks) {
        try {
          cb()
        } catch (err) {
          console.error("[WebTransport] wsReady callback threw:", err)
        }
      }
    }

    this.ws.onmessage = (msg) => {
      this.framesSeen++
      try {
        const parsed = JSON.parse(msg.data) as unknown
        // Attach-protocol frames carry a `type` discriminator; legacy
        // global-broadcast frames carry a `channel` discriminator. Routing
        // by which field is present lets the two coexist on the same WS.
        if (
          parsed &&
          typeof parsed === "object" &&
          "type" in (parsed as object)
        ) {
          if ((parsed as { type: unknown }).type === "pong") this.onPong()
          this.eventStreamInstance?.handleServerFrame(parsed)
          return
        }
        const event = parsed as WebEvent
        if (event.channel === WS_READY_CHANNEL) {
          this.readyResolve()
          // Application-level ready: the link is fully usable again. Reset the
          // backoff counter and clear the reconnect dialog. Reset happens here
          // (not in onopen) so a socket that opens then drops before `__ready__`
          // keeps growing its backoff instead of restarting from 1s.
          this.wsFailCount = 0
          this.lookAgain = false
          this.stopHandshakeTimer()
          this.slowHandshakes = 0
          this.roundTripMs =
            (Date.now() - this.attemptAt) / HANDSHAKE_ROUND_TRIPS
          this.updateLink({
            state: "connected",
            everReady: true,
            opening: false,
            trying: false,
            reason: null,
          })
          this.startHeartbeat()
          for (const waiter of [...this.firstReadyWaiters]) waiter()
          for (const cb of this.readyCallbacks) {
            try {
              cb()
            } catch (err) {
              console.error("[WebTransport] ready callback threw:", err)
            }
          }
          // A first `__ready__` after attempts that failed is one too: what
          // the page asked as it started may have failed with them.
          const missed = this.hasReadiedOnce || this.startFailed
          this.hasReadiedOnce = true
          if (missed) {
            // Reconnect path: server-side receiver_count was 0 during the
            // disconnect window, so any event fired in that gap was dropped.
            // Notify consumers to recover state (e.g. refetch snapshots).
            // Errors in user callbacks must not break sibling callbacks.
            for (const cb of this.reconnectCallbacks) {
              try {
                cb()
              } catch (err) {
                console.error("[WebTransport] reconnect callback threw:", err)
              }
            }
          }
          return
        }
        const handlers = this.handlers.get(event.channel)
        if (handlers) {
          for (const h of handlers) {
            h(event.payload)
          }
        }
      } catch {
        // ignore malformed messages
      }
    }

    this.ws.onclose = () => {
      this.ws = null
      this.wsOpen = false
      this.stopHeartbeat()
      this.stopHandshakeTimer()
      this.onSocketLost()
    }

    this.ws.onerror = () => {
      this.ws?.close()
    }

    return true
  }

  // The socket is gone: it closed, or never got ready.
  private onSocketLost() {
    // New subscribers (and any concurrent subscribe() calls in flight)
    // must wait for the next connection's `__ready__` before resolving.
    this.resetReady()
    // A close fired by destroy()/teardownWs() detaches handlers first, so
    // this runs only for genuine drops. Surface "reconnecting" immediately
    // (honest, instant) and let the backoff loop + health probe drive
    // recovery. We never log out here — only a definitive 401 from the
    // health probe can do that (see probeHealth).
    if (this.destroyed) return
    if (!this.hasReadiedOnce) this.startFailed = true
    this.setConnState("reconnecting")
    this.scheduleReconnect()
  }

  // Schedule the next reconnect attempt with exponential backoff. Each failed
  // cycle (a drop, or a probe that found the server unreachable) grows the
  // delay 1s → 2s → 4s → 8s (→ … → 32s on a page nobody sees, which is asked
  // again when it is shown); we keep retrying forever. The timer fires a
  // health probe (not a bare connectWs) so every attempt re-classifies the
  // failure — crucially catching a token that expired while we were offline.
  private scheduleReconnect() {
    if (this.destroyed) return
    this.updateLink({ trying: false })
    this.wsFailCount++
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer)
    const shift = Math.min(this.wsFailCount - 1, 8)
    const longest =
      document.visibilityState === "hidden"
        ? WS_BACKOFF_MAX_MS
        : WS_BACKOFF_WATCHED_MAX_MS
    const delay = Math.min(WS_BACKOFF_INITIAL_MS << shift, longest)
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null
      void this.probeHealth()
    }, delay)
  }

  // Authenticated liveness probe that classifies a dropped link into one of
  // three outcomes (see HEALTH_PROBE_TIMEOUT_MS). One at a time (a new one
  // drops the last first, `reconnectNow`); self-bounded by an AbortController
  // so a dead-but-listening server can't hang it.
  private async probeHealth(): Promise<void> {
    if (this.destroyed || this.probeController) return
    const token = getToken()
    if (!hasCodegCredentials()) {
      // No credentials to validate — treat as unauthorized rather than spin.
      this.markUnauthorized()
      return
    }
    const epoch = this.probeEpoch
    const controller = new AbortController()
    this.probeController = controller
    this.attemptAt = Date.now()
    this.updateLink({ trying: true })
    const timeout = setTimeout(
      () => {
        this.slowProbes++
        controller.abort()
      },
      Math.min(
        HEALTH_PROBE_TIMEOUT_MS * 2 ** this.slowProbes,
        HEALTH_PROBE_LONGEST_MS
      )
    )
    try {
      if (this.lookAgain) {
        this.lookAgain = false
        await reopenNativeRoute(controller.signal)
        if (this.destroyed || epoch !== this.probeEpoch) return
      }
      const res = await fetch(`${this.baseUrl}/api/health`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...codegAuthHeaders(token),
        },
        body: "{}",
        signal: controller.signal,
      })
      // Bail if the machine moved on while awaiting (unauthorized / teardown):
      // a stale completion must not reopen the socket or re-arm the backoff.
      if (this.destroyed || epoch !== this.probeEpoch) return
      this.slowProbes = 0
      if (res.status === 401) {
        // Server (or the proxy in front of it) rejected the request → the
        // session genuinely expired.
        this.markUnauthorized(
          unauthorizedSource(res.headers.get("www-authenticate"))
        )
        return
      }
      if (res.ok) {
        // Server up + token valid → rebuild the WS. onopen and the `__ready__`
        // frame will flip the dialog back to "connected". If the credentials vanished
        // between probe start and now (e.g. logout in another tab), connectWs
        // reports false → surface unauthorized rather than a stuck "reconnecting".
        if (!this.connectWs()) this.markUnauthorized()
        return
      }
      const reason = res.headers.get(NATIVE_ERROR_HEADER)
      if (reason !== null && NATIVE_REFUSALS.has(reason)) {
        this.markUnauthorized("codeg", reason)
        return
      }
      // Reachable but unhealthy (5xx, proxy error), or the mobile app could
      // not reach the computer. Server's coming up or degraded; keep
      // retrying without logging the user out.
      this.updateLink({ reason })
      this.lookAgain = true
      this.scheduleReconnect()
    } catch {
      if (this.destroyed || epoch !== this.probeEpoch) return
      // Network error / probe timeout → unreachable. Stay "reconnecting" and
      // keep backing off. Never give up, never discard the token.
      this.updateLink({ reason: null })
      this.lookAgain = true
      this.scheduleReconnect()
    } finally {
      clearTimeout(timeout)
      if (this.probeController === controller) this.probeController = null
    }
  }

  // Detach handlers BEFORE close() so the browser's async onclose can't see
  // this instance and drive a spurious state transition / backoff schedule.
  // Shared by connectWs (pre-rebuild), reconnectNow, markUnauthorized, and
  // destroy. Idempotent — a no-op when there's no live socket.
  private teardownWs() {
    this.stopHeartbeat()
    this.stopHandshakeTimer()
    if (this.ws) {
      this.ws.onopen = null
      this.ws.onmessage = null
      this.ws.onclose = null
      this.ws.onerror = null
      try {
        this.ws.close()
      } catch {
        // close() can throw on a socket in CONNECTING; the handlers are
        // already detached so the failure is inert.
      }
      this.ws = null
    }
    this.wsOpen = false
  }

  destroy() {
    this.destroyed = true
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
    if (this.proxyDiscoveryTimer) {
      clearTimeout(this.proxyDiscoveryTimer)
      this.proxyDiscoveryTimer = null
    }
    // Abort any in-flight health probe; the `destroyed` guard already blocks
    // its post-await branches, but this frees the request promptly.
    this.invalidateProbe()
    this.shellTunnelOff?.()
    this.shellTunnelOff = null
    this.nativeEventsOff?.()
    this.nativeEventsOff = null
    // Detach handlers + close via the shared teardown so the browser's async
    // onclose can't resurrect the state machine on an instance the caller
    // already discarded. The `destroyed` guard covers any handler already
    // dispatched before this detach.
    this.teardownWs()
    this.handlers.clear()
    this.reconnectCallbacks.clear()
    this.readyCallbacks.clear()
    this.wsReadyCallbacks.clear()
    this.connListeners.clear()
    this.eventStreamInstance?.destroy()
    this.eventStreamInstance = null
    for (const waiter of [...this.firstReadyWaiters]) waiter()
    // Settle any in-flight `subscribe()` awaiters so their promises don't
    // leak alongside the destroyed transport. Safe to call multiple times —
    // resolving an already-settled Promise is a no-op.
    this.readyResolve?.()
  }
}
