// Test doubles for the relay Shell side of the Shell ↔ App contract. Used by
// tests only; nothing in the app imports this module.

import { vi, type Mock } from "vitest"

import {
  RELAY_APP_FRAME_NAME,
  __setRelayShellLinkForTests,
  type AppToShellMessage,
  type RelayShellLink,
  type ShellEventMessage,
  type ShellToAppMessage,
} from "./embedded"

/** A Shell that records what the app posts and answers when told to. */
export class FakeShellLink implements RelayShellLink {
  readonly hostVersion = "0.55.0"
  readonly hostName = "test-host"
  readonly sent: AppToShellMessage[] = []
  /** What the fake Shell lists in its hello-ack; tests change it. */
  readonly features = new Set<string>()
  private readonly listeners = new Map<
    string,
    (message: ShellToAppMessage) => void
  >()

  supports(feature: string): boolean {
    return this.features.has(feature)
  }

  post(message: AppToShellMessage): void {
    this.sent.push(message)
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

  private readonly eventListeners = new Set<
    (message: ShellEventMessage) => void
  >()

  onEvent(listener: (message: ShellEventMessage) => void): () => void {
    this.eventListeners.add(listener)
    return () => {
      this.eventListeners.delete(listener)
    }
  }

  private readonly tunnelReadyListeners = new Set<() => void>()

  onTunnelReady(listener: () => void): () => void {
    this.tunnelReadyListeners.add(listener)
    return () => {
      this.tunnelReadyListeners.delete(listener)
    }
  }

  /** Tell the app the tunnel is ready again, as the port would. */
  deliverTunnelReady(): void {
    for (const listener of [...this.tunnelReadyListeners]) listener()
  }

  /** How many tunnel-ready listeners are subscribed. */
  tunnelReadyListenerCount(): number {
    return this.tunnelReadyListeners.size
  }

  /** Hand the app a message, as the port would. */
  deliver(message: ShellToAppMessage): void {
    this.listeners.get(message.id)?.(message)
  }

  /** Hand the app a message about the app as a whole, as the port would. */
  deliverEvent(message: ShellEventMessage): void {
    for (const listener of [...this.eventListeners]) listener(message)
  }

  /** How many app-wide listeners are subscribed. */
  eventListenerCount(): number {
    return this.eventListeners.size
  }

  isListening(id: string): boolean {
    return this.listeners.has(id)
  }

  /** What the app posted of one kind, in order. */
  posted<K extends AppToShellMessage["type"]>(
    type: K
  ): Extract<AppToShellMessage, { type: K }>[] {
    return this.sent.filter(
      (message): message is Extract<AppToShellMessage, { type: K }> =>
        message.type === type
    )
  }

  /** The last `ws-open` the app posted. */
  lastOpen(): Extract<AppToShellMessage, { type: "ws-open" }> {
    const opens = this.posted("ws-open")
    const last = opens[opens.length - 1]
    if (!last) throw new Error("no ws-open was posted")
    return last
  }
}

/**
 * Make this document look like the app inside a Shell: the iframe name, a
 * parent window that is not this one, and `link` as the port to the Shell.
 * Returns the stand-in parent, whose `postMessage` is a spy.
 */
export interface FakeShellParent {
  postMessage: Mock
}

export function enterRelayShell(link: RelayShellLink | null): FakeShellParent {
  const parent = { postMessage: vi.fn() }
  window.name = RELAY_APP_FRAME_NAME
  Object.defineProperty(window, "parent", {
    value: parent,
    configurable: true,
    writable: true,
  })
  __setRelayShellLinkForTests(link)
  return parent
}

/** Undo `enterRelayShell`. */
export function leaveRelayShell(): void {
  __setRelayShellLinkForTests(null)
  window.name = ""
  Object.defineProperty(window, "parent", {
    value: window,
    configurable: true,
    writable: true,
  })
}
