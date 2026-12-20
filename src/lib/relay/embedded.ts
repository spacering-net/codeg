// The app inside a relay Shell.
//
// Reached through a relay, this app runs in a same-origin iframe the Shell
// page creates. The Shell's service worker carries every HTTP request of the
// frame through the encrypted tunnel; what it cannot carry — WebSockets and
// uploads too large to buffer — goes over a `MessagePort` the app asks the
// Shell for once. The iframe name and the messages below are the whole
// contract between a Shell (shipped with the relay) and this app (shipped with
// the Host), so they change only together with a new iframe name.
//
// Either side may be the newer one. What a Shell offers beyond the first
// version of the contract it lists in its hello-ack (`features`), and the app
// uses such a message only if it is listed; a message the other side does not
// know is ignored (this file ignores unknown types, and so did every earlier
// version of it).

import { isNativeRelayRoute } from "@/lib/transport/detect"

/** The name of the app's iframe; its suffix is the contract version. */
export const RELAY_APP_FRAME_NAME = "codeg-relay-app/1"

/**
 * Shell features (hello-ack `features`):
 * - `http`: the Shell carries HTTP requests over the port (`shell-http.ts`).
 * - `tunnel-ready`: the Shell says when its tunnel is (again) ready.
 * - `locale`: the Shell takes `{type: "locale"}` (the language the app is
 *   shown in) for its own screens.
 */
export const SHELL_FEATURE_HTTP = "http"
export const SHELL_FEATURE_TUNNEL_READY = "tunnel-ready"
export const SHELL_FEATURE_LOCALE = "locale"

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

/**
 * Whether this page reaches its computer through a relay: inside the relay
 * Shell, or in the mobile app over the relay. Either way the Host's bridge
 * signs the device in and refuses what relayed callers may not do (the
 * account, remote access settings), and the page's own address is not one
 * the computer can be reached at. Only the transport differs: what goes
 * through the Shell's frame asks {@link isRelayEmbedded}.
 */
export function isReachedThroughRelay(): boolean {
  return isRelayEmbedded() || isNativeRelayRoute()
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
  | {
      type: "http"
      id: string
      method: string
      /** Starts with `/`. */
      path: string
      /** Without the leading `?`; may be empty. */
      query: string
      headers: [string, string][]
      body: ArrayBuffer | null
    }
  | { type: "http-cancel"; id: string }
  /** The language the app is shown in (`en`, `zh-CN`, …). */
  | { type: "locale"; locale: string }

export type ShellUploadErrorCode = "too_large" | "tunnel" | "aborted"
export type ShellHttpErrorCode = "too_large" | "tunnel"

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
  | {
      type: "http-done"
      id: string
      status: number
      headers: [string, string][]
      body: ArrayBuffer | null
    }
  | {
      type: "http-error"
      id: string
      code: ShellHttpErrorCode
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
  /** Whether the Shell listed `feature` in its hello-ack. */
  supports(feature: string): boolean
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
  /**
   * Hear when the Shell's tunnel is (again) ready (`tunnel-ready`). Not
   * kept for later listeners: only a live socket's reconnect cares. The
   * returned function removes the listener.
   */
  onTunnelReady(listener: () => void): () => void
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
  "http-done",
  "http-error",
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
  /** Absent from Shells older than the list. */
  features?: unknown
}

function ackFeatures(ack: HelloAck): Set<string> {
  const list = Array.isArray(ack.features) ? ack.features : []
  return new Set(list.filter((f): f is string => typeof f === "string"))
}

function isTunnelReady(value: unknown): boolean {
  return (
    !!value &&
    typeof value === "object" &&
    (value as { type?: unknown }).type === "tunnel-ready"
  )
}

function isHelloAck(value: unknown): value is HelloAck {
  if (!value || typeof value !== "object") return false
  const { type, v } = value as { type?: unknown; v?: unknown }
  return type === "hello-ack" && v === CONTRACT_VERSION
}

class PortLink implements RelayShellLink {
  readonly hostVersion: string
  readonly hostName: string
  private readonly features: Set<string>
  private readonly port: MessagePort
  private readonly listeners = new Map<
    string,
    (message: ShellToAppMessage) => void
  >()
  private readonly eventListeners = new Set<
    (message: ShellEventMessage) => void
  >()
  private pendingEvents: ShellEventMessage[] = []
  private readonly tunnelReadyListeners = new Set<() => void>()

  constructor(port: MessagePort, ack: HelloAck) {
    this.port = port
    this.hostVersion =
      typeof ack.hostVersion === "string" ? ack.hostVersion : ""
    this.hostName = typeof ack.hostName === "string" ? ack.hostName : ""
    this.features = ackFeatures(ack)
    port.addEventListener("message", (event: MessageEvent) => {
      const data: unknown = event.data
      if (isShellMessage(data)) {
        this.listeners.get(data.id)?.(data)
        return
      }
      if (isShellEvent(data)) {
        this.dispatchEvent(data)
        return
      }
      if (isTunnelReady(data)) {
        for (const listener of [...this.tunnelReadyListeners]) {
          try {
            listener()
          } catch (err) {
            console.error("[relay] tunnel-ready listener threw:", err)
          }
        }
      }
    })
  }

  supports(feature: string): boolean {
    return this.features.has(feature)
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

  onTunnelReady(listener: () => void): () => void {
    this.tunnelReadyListeners.add(listener)
    return () => {
      this.tunnelReadyListeners.delete(listener)
    }
  }

  close(): void {
    this.listeners.clear()
    this.eventListeners.clear()
    this.tunnelReadyListeners.clear()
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
