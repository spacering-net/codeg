// The app inside a relay Shell.
//
// Reached through a relay, this app runs in a same-origin iframe the Shell
// page creates. The Shell's service worker carries every HTTP request of the
// frame through the encrypted tunnel; what it cannot carry — WebSockets and
// uploads too large to buffer — goes over a `MessagePort` the app asks the
// Shell for once. The iframe name and the messages below are the whole
// contract between a Shell (shipped with the relay) and this app (shipped with
// the Host), so they change only together with a new iframe name.

/** The name of the app's iframe; its suffix is the contract version. */
export const RELAY_APP_FRAME_NAME = "codeg-relay-app/1"

const CONTRACT_VERSION = 1
// The Shell creates the iframe only once its tunnel is ready and it listens
// for the hello before the frame can run any script, so a missing answer
// means a Shell that does not speak this contract, not a slow one.
const HELLO_TIMEOUT_MS = 10_000

/**
 * Whether this document is the app inside a relay Shell. Synchronous, so it
 * can steer decisions made at startup (which WebSocket to construct, whether
 * to register a service worker) before any message is exchanged.
 */
export function isRelayEmbedded(): boolean {
  if (typeof window === "undefined") return false
  try {
    return window.name === RELAY_APP_FRAME_NAME && window.parent !== window
  } catch {
    // A cross-origin parent can make the comparison throw in some engines;
    // such a parent is not a Shell.
    return false
  }
}

export type AppToShellMessage =
  | {
      type: "ws-open"
      id: string
      path: string
      query: string
      protocols: string[]
    }
  | { type: "ws-send"; id: string; data: string | ArrayBuffer }
  | { type: "ws-close"; id: string; code: number; reason: string }
  | {
      type: "upload"
      id: string
      path: string
      fields: [string, string][]
      files: { field: string; file: File }[]
    }
  | { type: "upload-cancel"; id: string }

export type ShellUploadErrorCode = "too_large" | "tunnel" | "aborted"

export type ShellToAppMessage =
  | { type: "ws-accept"; id: string; protocol: string | null }
  | { type: "ws-reject"; id: string; status: number }
  | { type: "ws-message"; id: string; data: string | ArrayBuffer }
  | {
      type: "ws-close"
      id: string
      code: number
      reason: string
      wasClean: boolean
    }
  | { type: "ws-error"; id: string }
  | { type: "upload-progress"; id: string; sent: number; total: number }
  | {
      type: "upload-done"
      id: string
      status: number
      headers: [string, string][]
      body: string
    }
  | {
      type: "upload-error"
      id: string
      code: ShellUploadErrorCode
      message: string
    }

/**
 * What the Shell tells the app as a whole rather than about one socket or
 * upload, so these carry no `id`. `open-conversation` is a tapped push
 * notification: the Shell has already checked it names the Host this tunnel
 * reaches, so the id is one of this Host's conversations.
 */
export type ShellEventMessage = {
  type: "open-conversation"
  conversationId: number
}

/** The app's end of the port the Shell answered the hello on. */
export interface RelayShellLink {
  /** Codeg version of the Host behind the tunnel, as the Shell reported it. */
  readonly hostVersion: string
  /** Name of the Host behind the tunnel, as the Shell reported it. */
  readonly hostName: string
  post(message: AppToShellMessage): void
  /**
   * Receive the Shell's messages about one socket or upload. One listener per
   * id; the returned function removes it.
   */
  listen(id: string, listener: (message: ShellToAppMessage) => void): () => void
  /**
   * Receive the Shell's messages about the app as a whole. Events that came
   * before any listener are handed to the first one; the returned function
   * removes it.
   */
  onEvent(listener: (message: ShellEventMessage) => void): () => void
}

const SHELL_MESSAGE_TYPES = new Set<string>([
  "ws-accept",
  "ws-reject",
  "ws-message",
  "ws-close",
  "ws-error",
  "upload-progress",
  "upload-done",
  "upload-error",
])

function isShellMessage(value: unknown): value is ShellToAppMessage {
  if (!value || typeof value !== "object") return false
  const { type, id } = value as { type?: unknown; id?: unknown }
  return (
    typeof type === "string" &&
    SHELL_MESSAGE_TYPES.has(type) &&
    typeof id === "string"
  )
}

/** Whether `value` is a well-formed {@link ShellEventMessage}. */
export function isShellEvent(value: unknown): value is ShellEventMessage {
  if (!value || typeof value !== "object") return false
  const { type, conversationId } = value as {
    type?: unknown
    conversationId?: unknown
  }
  return (
    type === "open-conversation" &&
    typeof conversationId === "number" &&
    Number.isSafeInteger(conversationId) &&
    conversationId > 0
  )
}

// Events kept for a listener that has not subscribed yet. The Shell forwards
// a queued "open conversation" as soon as any part of the app said hello,
// which can be the event socket before the component that handles it has
// mounted. Only the newest few matter: they are taps on notifications.
const PENDING_EVENTS_MAX = 4

interface HelloAck {
  type: "hello-ack"
  v: number
  hostVersion?: unknown
  hostName?: unknown
}

function isHelloAck(value: unknown): value is HelloAck {
  if (!value || typeof value !== "object") return false
  const { type, v } = value as { type?: unknown; v?: unknown }
  return type === "hello-ack" && v === CONTRACT_VERSION
}

class PortLink implements RelayShellLink {
  readonly hostVersion: string
  readonly hostName: string
  private readonly port: MessagePort
  private readonly listeners = new Map<
    string,
    (message: ShellToAppMessage) => void
  >()
  private readonly eventListeners = new Set<
    (message: ShellEventMessage) => void
  >()
  private pendingEvents: ShellEventMessage[] = []

  constructor(port: MessagePort, ack: HelloAck) {
    this.port = port
    this.hostVersion =
      typeof ack.hostVersion === "string" ? ack.hostVersion : ""
    this.hostName = typeof ack.hostName === "string" ? ack.hostName : ""
    port.addEventListener("message", (event: MessageEvent) => {
      const data: unknown = event.data
      if (isShellMessage(data)) {
        this.listeners.get(data.id)?.(data)
        return
      }
      if (isShellEvent(data)) this.dispatchEvent(data)
    })
  }

  private dispatchEvent(message: ShellEventMessage): void {
    if (this.eventListeners.size === 0) {
      this.pendingEvents.push(message)
      if (this.pendingEvents.length > PENDING_EVENTS_MAX) {
        this.pendingEvents.shift()
      }
      return
    }
    for (const listener of [...this.eventListeners]) listener(message)
  }

  post(message: AppToShellMessage): void {
    // Nothing is transferred: an ArrayBuffer a caller hands to `send` stays
    // usable after it, as with a real WebSocket, and a File is cloned by
    // reference to the same file on disk.
    this.port.postMessage(message)
  }

  listen(
    id: string,
    listener: (message: ShellToAppMessage) => void
  ): () => void {
    this.listeners.set(id, listener)
    return () => {
      if (this.listeners.get(id) === listener) this.listeners.delete(id)
    }
  }

  onEvent(listener: (message: ShellEventMessage) => void): () => void {
    this.eventListeners.add(listener)
    const pending = this.pendingEvents
    this.pendingEvents = []
    for (const message of pending) listener(message)
    return () => {
      this.eventListeners.delete(listener)
    }
  }

  close(): void {
    this.listeners.clear()
    this.eventListeners.clear()
    this.pendingEvents = []
    this.port.close()
  }
}

let linkPromise: Promise<RelayShellLink> | null = null
let activeLink: PortLink | null = null

function handshake(timeoutMs: number): Promise<RelayShellLink> {
  return new Promise<RelayShellLink>((resolve, reject) => {
    if (!isRelayEmbedded()) {
      reject(new Error("Not running inside a Codeg relay shell"))
      return
    }
    const channel = new MessageChannel()
    const port = channel.port1
    const onHello = (event: MessageEvent) => {
      const data: unknown = event.data
      if (!isHelloAck(data)) return
      clearTimeout(timer)
      port.removeEventListener("message", onHello)
      // Installed in the same task the ack arrived in, so no later message on
      // the port can slip past both listeners.
      const link = new PortLink(port, data)
      activeLink = link
      resolve(link)
    }
    const timer = setTimeout(() => {
      port.removeEventListener("message", onHello)
      port.close()
      reject(new Error(`The relay shell did not answer within ${timeoutMs} ms`))
    }, timeoutMs)
    port.addEventListener("message", onHello)
    port.start()
    try {
      window.parent.postMessage(
        { type: "codeg-relay-hello", v: CONTRACT_VERSION },
        window.location.origin,
        [channel.port2]
      )
    } catch (err) {
      clearTimeout(timer)
      port.close()
      reject(err instanceof Error ? err : new Error(String(err)))
    }
  })
}

/**
 * The port to the Shell, asked for on first use and shared by every socket
 * and upload of this document. A failed handshake is forgotten, so the next
 * caller asks again instead of inheriting the failure for the page's life.
 */
export function connectRelayShell(): Promise<RelayShellLink> {
  if (!linkPromise) {
    const attempt = handshake(HELLO_TIMEOUT_MS)
    linkPromise = attempt
    attempt.catch(() => {
      if (linkPromise === attempt) linkPromise = null
    })
  }
  return linkPromise
}

/**
 * Test-only: replace the memoized link (`null` forgets it and closes a real
 * port a handshake opened). A no-op outside vitest.
 * @internal
 */
export function __setRelayShellLinkForTests(link: RelayShellLink | null): void {
  if (process.env.NODE_ENV !== "test") return
  activeLink?.close()
  activeLink = null
  linkPromise = link ? Promise.resolve(link) : null
}
