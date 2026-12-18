/**
 * Test helper: an in-memory `MessageChannel` whose ports deliver messages
 * asynchronously (one microtask later, like the real thing) and remember
 * what they received. Nothing is cloned or transferred.
 */
import type { PortLike } from "../sw/protocol.ts"

function messageType(message: unknown): string {
  if (typeof message !== "object" || message === null) return ""
  return String((message as { type?: unknown }).type)
}

export class FakePort implements PortLike {
  onmessage: ((event: MessageEvent) => void) | null = null
  peer: FakePort | null = null
  closed = false
  /** Messages delivered to this port, in order. */
  readonly received: unknown[] = []

  postMessage(message: unknown): void {
    const peer = this.peer
    if (this.closed || !peer) return
    queueMicrotask(() => {
      if (peer.closed) return
      peer.received.push(message)
      peer.onmessage?.({ data: message } as MessageEvent)
    })
  }

  close(): void {
    this.closed = true
  }

  /** The `type`s of the messages received so far. */
  types(): string[] {
    return this.received.map(messageType)
  }
}

export function fakeChannel(): { port1: FakePort; port2: FakePort } {
  const port1 = new FakePort()
  const port2 = new FakePort()
  port1.peer = port2
  port2.peer = port1
  return { port1, port2 }
}

/** Lets queued microtasks and already-due timers run. */
export function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0))
}
