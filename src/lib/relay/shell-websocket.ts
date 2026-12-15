// A WebSocket carried by the relay Shell.
//
// Inside the Shell the app cannot open a WebSocket of its own: the socket
// would go to the relay's origin, which has no Codeg behind it, and a service
// worker cannot intercept the upgrade. The Shell opens it inside its tunnel
// instead, and this class gives the app's code the same object it would get
// from `new WebSocket(...)`: the same states with the same numbers, the same
// handlers and events, the same errors for misuse.

import {
  connectRelayShell,
  type RelayShellLink,
  type ShellToAppMessage,
} from "./embedded"

// After `close()` on an open socket the Shell answers with its own
// `ws-close`; a Shell that never does must not leave the socket CLOSING for
// the page's life. Matches the wait a browser gives a server's close frame.
const CLOSE_ACK_TIMEOUT_MS = 5_000
// RFC 6455: a close reason fits in a control frame with its 2-byte code.
const MAX_CLOSE_REASON_BYTES = 123

let nextSocketId = 0

interface Target {
  href: string
  path: string
  query: string
}

// Only this page's own origin is reachable through the tunnel, so an address
// elsewhere is refused up front rather than silently sent to the Host.
function resolveTarget(url: string | URL): Target {
  let parsed: URL
  try {
    parsed = new URL(String(url), window.location.href)
  } catch {
    throw new DOMException(`Invalid URL: ${String(url)}`, "SyntaxError")
  }
  const scheme = parsed.protocol.replace(/^ws/, "http")
  if (scheme !== "http:" && scheme !== "https:") {
    throw new DOMException(
      `Unsupported WebSocket scheme: ${parsed.protocol}`,
      "SyntaxError"
    )
  }
  if (parsed.host !== window.location.host) {
    throw new DOMException(
      `A relayed WebSocket can only reach this page's origin: ${parsed.href}`,
      "SyntaxError"
    )
  }
  return {
    href: parsed.href,
    path: parsed.pathname,
    query: parsed.search.replace(/^\?/, ""),
  }
}

function toPayload(
  data: string | ArrayBufferLike | ArrayBufferView
): string | ArrayBuffer {
  if (typeof data === "string") return data
  // Always a copy: the caller may reuse its buffer right after `send`.
  if (ArrayBuffer.isView(data)) {
    const view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
    return view.slice().buffer
  }
  return new Uint8Array(data).slice().buffer
}

export class ShellWebSocket {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSING = 2
  static readonly CLOSED = 3
  readonly CONNECTING = 0
  readonly OPEN = 1
  readonly CLOSING = 2
  readonly CLOSED = 3

  readonly url: string
  readonly extensions = ""
  readonly bufferedAmount = 0
  binaryType: BinaryType = "blob"

  onopen: ((event: Event) => void) | null = null
  onmessage: ((event: MessageEvent) => void) | null = null
  onerror: ((event: Event) => void) | null = null
  onclose: ((event: CloseEvent) => void) | null = null

  private state: number = ShellWebSocket.CONNECTING
  private acceptedProtocol = ""
  private readonly id: string
  private link: RelayShellLink | null = null
  private unlisten: (() => void) | null = null
  private closeTimer: ReturnType<typeof setTimeout> | null = null

  constructor(url: string | URL, protocols?: string | string[]) {
    const target = resolveTarget(url)
    this.url = target.href
    this.id = `ws-${++nextSocketId}`
    const list =
      protocols === undefined
        ? []
        : typeof protocols === "string"
          ? [protocols]
          : [...protocols]
    connectRelayShell().then(
      (link) => this.start(link, target, list),
      () => this.fail()
    )
  }

  get readyState(): number {
    return this.state
  }

  /** The subprotocol the Host selected; empty until the socket is open. */
  get protocol(): string {
    return this.acceptedProtocol
  }

  send(data: string | ArrayBufferLike | ArrayBufferView): void {
    if (this.state === ShellWebSocket.CONNECTING) {
      throw new DOMException(
        "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.",
        "InvalidStateError"
      )
    }
    // A closing or closed socket drops what it is given, as a real one does.
    if (this.state !== ShellWebSocket.OPEN || !this.link) return
    this.link.post({ type: "ws-send", id: this.id, data: toPayload(data) })
  }

  close(code?: number, reason?: string): void {
    if (
      code !== undefined &&
      code !== 1000 &&
      !(code >= 3000 && code <= 4999)
    ) {
      throw new DOMException(
        `The close code must be 1000 or in 3000-4999, not ${code}.`,
        "InvalidAccessError"
      )
    }
    const why = reason ?? ""
    if (new TextEncoder().encode(why).length > MAX_CLOSE_REASON_BYTES) {
      throw new DOMException(
        "The close reason must not be greater than 123 UTF-8 bytes.",
        "SyntaxError"
      )
    }
    if (
      this.state === ShellWebSocket.CLOSING ||
      this.state === ShellWebSocket.CLOSED
    ) {
      return
    }
    if (this.state === ShellWebSocket.CONNECTING) {
      // A socket closed before it opened fails, as a real one does: error,
      // then close 1006, both after the caller's code has run. The Shell is
      // told to drop the stream if it was asked to open one.
      this.state = ShellWebSocket.CLOSING
      this.postClose(code ?? 1000, why)
      setTimeout(() => this.fail(), 0)
      return
    }
    this.state = ShellWebSocket.CLOSING
    this.postClose(code ?? 1000, why)
    this.closeTimer = setTimeout(
      () => this.finish(1006, "", false),
      CLOSE_ACK_TIMEOUT_MS
    )
  }

  private start(link: RelayShellLink, target: Target, protocols: string[]) {
    // Closed while the port to the Shell was still being set up: nothing was
    // opened, so there is nothing to tell the Shell.
    if (this.state !== ShellWebSocket.CONNECTING) return
    this.link = link
    this.unlisten = link.listen(this.id, (message) => this.receive(message))
    try {
      link.post({
        type: "ws-open",
        id: this.id,
        path: target.path,
        query: target.query,
        protocols,
      })
    } catch {
      this.fail()
    }
  }

  private postClose(code: number, reason: string) {
    this.link?.post({ type: "ws-close", id: this.id, code, reason })
  }

  private receive(message: ShellToAppMessage) {
    switch (message.type) {
      case "ws-accept":
        if (this.state !== ShellWebSocket.CONNECTING) return
        this.acceptedProtocol = message.protocol ?? ""
        // OPEN before `onopen`, so a handler that sends right away can.
        this.state = ShellWebSocket.OPEN
        this.onopen?.(new Event("open"))
        return
      case "ws-reject":
        // A refused upgrade looks to a page like any failed connection: the
        // browser never exposes the HTTP status either.
        if (this.state === ShellWebSocket.CONNECTING) this.fail()
        return
      case "ws-message": {
        if (this.state !== ShellWebSocket.OPEN) return
        const data =
          typeof message.data === "string" || this.binaryType === "arraybuffer"
            ? message.data
            : new Blob([message.data])
        this.onmessage?.(
          new MessageEvent("message", {
            data,
            origin: window.location.origin,
          })
        )
        return
      }
      case "ws-error":
        // The Shell follows it with `ws-close` 1006.
        if (this.state === ShellWebSocket.CLOSED) return
        this.onerror?.(new Event("error"))
        return
      case "ws-close":
        this.finish(message.code, message.reason, message.wasClean)
        return
      default:
        return
    }
  }

  // Error, then close 1006: what a browser reports for a connection that
  // could not be made or was lost.
  private fail() {
    if (this.state === ShellWebSocket.CLOSED) return
    this.onerror?.(new Event("error"))
    this.finish(1006, "", false)
  }

  private finish(code: number, reason: string, wasClean: boolean) {
    if (this.state === ShellWebSocket.CLOSED) return
    this.state = ShellWebSocket.CLOSED
    if (this.closeTimer) {
      clearTimeout(this.closeTimer)
      this.closeTimer = null
    }
    this.unlisten?.()
    this.unlisten = null
    this.onclose?.(new CloseEvent("close", { code, reason, wasClean }))
  }
}
