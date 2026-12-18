/**
 * One Device connection to one relay (protocol §5): open the WebSocket, send
 * the `pair`/`resume` hello, wait for `accepted`. After that the socket only
 * carries binary frames (Noise messages), which `RelayConnection` buffers
 * until the handshake code or the tunnel takes them.
 */
import type { LinkRelay } from "../proto/frame.ts"
import {
  CloseCode,
  deviceConnectUrl,
  parseDeviceAccepted,
  serializeDeviceHello,
  type DeviceHello,
} from "../proto/wire.ts"

/** The part of the DOM `WebSocket` this module uses (tests inject a fake). */
export interface WebSocketLike {
  binaryType: BinaryType
  readonly readyState: number
  send(data: string | ArrayBuffer | Uint8Array): void
  close(code?: number, reason?: string): void
  onopen: ((ev: Event) => unknown) | null
  onmessage: ((ev: MessageEvent) => unknown) | null
  onclose: ((ev: CloseEvent) => unknown) | null
  onerror: ((ev: Event) => unknown) | null
}

export type WebSocketFactory = (url: string) => WebSocketLike

const defaultFactory: WebSocketFactory = (url) => new WebSocket(url)
let socketFactory: WebSocketFactory = defaultFactory

/** Replaces how sockets are created (tests); `null` restores the default. */
export function setWebSocketFactory(factory: WebSocketFactory | null): void {
  socketFactory = factory ?? defaultFactory
}

export type ConnectErrorCode =
  | "host_offline"
  | "credential"
  | "unknown_device"
  | "superseded"
  | "over_limit"
  | "rate_limited"
  | "draining"
  | "timeout"
  | "protocol"
  | "unreachable"
  | "aborted"

/** A relay attempt that ended before or during the handshake. */
export class ConnectError extends Error {
  readonly code: ConnectErrorCode
  /** The WebSocket close code, when the socket was closed by the far end. */
  readonly closeCode: number | null

  constructor(code: ConnectErrorCode, message?: string, closeCode?: number) {
    super(message ? `${code}: ${message}` : code)
    this.name = "ConnectError"
    this.code = code
    this.closeCode = closeCode ?? null
  }
}

/** Device-side meaning of a relay (or Host) close code (protocol §6). */
export function closeCodeToError(code: number): ConnectErrorCode {
  switch (code) {
    case CloseCode.HOST_OFFLINE:
      return "host_offline"
    case CloseCode.BAD_CREDENTIAL:
      return "credential"
    case CloseCode.REFUSED:
      return "unknown_device"
    case CloseCode.PAIR_SUPERSEDED:
      return "superseded"
    case CloseCode.OVER_LIMIT:
      return "over_limit"
    case CloseCode.RATE_LIMITED:
      return "rate_limited"
    case CloseCode.DRAINING:
      return "draining"
    case CloseCode.TIMEOUT:
      return "timeout"
    case CloseCode.PROTOCOL:
      return "protocol"
    default:
      return "unreachable"
  }
}

/** Opening the socket and getting `accepted` must not take longer. */
export const ACCEPT_TIMEOUT_MS = 15_000

const WS_OPEN = 1

export function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException("Aborted", "AbortError")
}

interface MessageWaiter {
  resolve: (bytes: Uint8Array) => void
  reject: (err: unknown) => void
}

/**
 * A relay socket past `accepted`: binary messages in order, plus the close.
 * Messages that arrive before anyone listens are queued, so nothing is lost
 * between the Noise handshake and the tunnel taking over.
 */
export class RelayConnection {
  readonly relay: LinkRelay
  readonly connId: string
  private readonly ws: WebSocketLike
  private readonly inbox: Uint8Array[] = []
  private closeInfo: { code: number; reason: string } | null = null
  private waiter: MessageWaiter | null = null
  private onMessage: ((bytes: Uint8Array) => void) | null = null
  private onClose: ((code: number, reason: string) => void) | null = null

  /** Internal: built by `connectRelay`. */
  constructor(ws: WebSocketLike, relay: LinkRelay, connId: string) {
    this.ws = ws
    this.relay = relay
    this.connId = connId
    ws.onmessage = (ev) => this.handleMessage(ev.data)
    ws.onclose = (ev) => this.handleClose(ev.code, ev.reason)
    ws.onerror = null
  }

  get closed(): boolean {
    return this.closeInfo !== null
  }

  /** Close code and reason once the socket is closed. */
  get closeState(): { code: number; reason: string } | null {
    return this.closeInfo
  }

  send(bytes: Uint8Array): void {
    if (this.closeInfo || this.ws.readyState !== WS_OPEN) return
    this.ws.send(bytes)
  }

  /** Closes the socket; local close codes are reported to `onClose` too. */
  close(code = 1000, reason = ""): void {
    if (this.closeInfo) return
    try {
      this.ws.close(code, reason)
    } catch {
      // An invalid code for this browser: fall back to a plain close.
      this.ws.close()
    }
    this.handleClose(code, reason)
  }

  /** The next binary message (handshake). Rejects with `ConnectError`. */
  next(timeoutMs: number): Promise<Uint8Array> {
    const queued = this.inbox.shift()
    if (queued) return Promise.resolve(queued)
    if (this.closeInfo) return Promise.reject(this.closedError())
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiter = null
        this.close(CloseCode.TIMEOUT, "handshake timeout")
        reject(new ConnectError("timeout", "no handshake message"))
      }, timeoutMs)
      this.waiter = {
        resolve: (bytes) => {
          clearTimeout(timer)
          resolve(bytes)
        },
        reject: (err) => {
          clearTimeout(timer)
          reject(err)
        },
      }
    })
  }

  /**
   * Hands every further message (queued ones first) and the close to the
   * tunnel. `onClose` runs once, also for a close that already happened.
   */
  attach(
    onMessage: (bytes: Uint8Array) => void,
    onClose: (code: number, reason: string) => void
  ): void {
    this.onMessage = onMessage
    this.onClose = onClose
    for (const bytes of this.inbox.splice(0)) onMessage(bytes)
    if (this.closeInfo) {
      const info = this.closeInfo
      queueMicrotask(() => onClose(info.code, info.reason))
    }
  }

  private closedError(): ConnectError {
    const info = this.closeInfo ?? { code: 1006, reason: "" }
    return new ConnectError(
      closeCodeToError(info.code),
      info.reason || `closed with ${info.code}`,
      info.code
    )
  }

  private handleMessage(data: unknown): void {
    if (this.closeInfo) return
    if (!(data instanceof ArrayBuffer)) {
      // Only binary frames are allowed after `accepted` (protocol §5).
      this.close(CloseCode.PROTOCOL, "unexpected text frame")
      return
    }
    const bytes = new Uint8Array(data)
    if (this.onMessage) {
      this.onMessage(bytes)
    } else if (this.waiter) {
      const w = this.waiter
      this.waiter = null
      w.resolve(bytes)
    } else {
      this.inbox.push(bytes)
    }
  }

  private handleClose(code: number, reason: string): void {
    if (this.closeInfo) return
    this.closeInfo = { code, reason }
    this.ws.onmessage = null
    this.ws.onclose = null
    if (this.waiter) {
      const w = this.waiter
      this.waiter = null
      w.reject(this.closedError())
    }
    this.onClose?.(code, reason)
  }
}

export interface ConnectOptions {
  signal?: AbortSignal
  timeoutMs?: number
}

/**
 * Opens `wss://<relay>/v1/connect/<hostId>`, sends `hello` and resolves on
 * `accepted`. A close before that rejects with the mapped `ConnectError`.
 */
export function connectRelay(
  relay: LinkRelay,
  hostId: string,
  hello: DeviceHello,
  opts: ConnectOptions = {}
): Promise<RelayConnection> {
  const { signal } = opts
  if (signal?.aborted) return Promise.reject(abortReason(signal))
  let ws: WebSocketLike
  try {
    ws = socketFactory(deviceConnectUrl(relay.url, hostId))
    ws.binaryType = "arraybuffer"
  } catch (e) {
    return Promise.reject(
      new ConnectError("unreachable", e instanceof Error ? e.message : "")
    )
  }
  return new Promise((resolve, reject) => {
    let settled = false
    const finish = (err: unknown, conn?: RelayConnection) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      signal?.removeEventListener("abort", onAbort)
      if (conn) {
        resolve(conn)
        return
      }
      ws.onopen = null
      ws.onmessage = null
      ws.onclose = null
      ws.onerror = null
      reject(err)
    }
    const abandon = (code: number, reason: string, err: unknown) => {
      try {
        ws.close(code, reason)
      } catch {
        ws.close()
      }
      finish(err)
    }
    const onAbort = () => {
      abandon(1000, "aborted", signal ? abortReason(signal) : undefined)
    }
    const timer = setTimeout(
      () =>
        abandon(
          1000,
          "timeout",
          new ConnectError("timeout", "relay did not accept in time")
        ),
      opts.timeoutMs ?? ACCEPT_TIMEOUT_MS
    )
    signal?.addEventListener("abort", onAbort)
    ws.onopen = () => {
      try {
        ws.send(serializeDeviceHello(hello))
      } catch {
        // The close that follows reports the failure.
      }
    }
    ws.onmessage = (ev) => {
      if (typeof ev.data !== "string") {
        abandon(
          CloseCode.PROTOCOL,
          "binary before accepted",
          new ConnectError("protocol", "binary frame before accepted")
        )
        return
      }
      let connId: string
      try {
        connId = parseDeviceAccepted(ev.data).connId
      } catch (e) {
        abandon(
          CloseCode.PROTOCOL,
          "bad accepted",
          new ConnectError("protocol", e instanceof Error ? e.message : "")
        )
        return
      }
      // The constructor takes over the socket's handlers.
      finish(null, new RelayConnection(ws, relay, connId))
    }
    ws.onclose = (ev) => {
      finish(
        new ConnectError(
          closeCodeToError(ev.code),
          ev.reason || `closed with ${ev.code}`,
          ev.code
        )
      )
    }
    ws.onerror = null
  })
}
