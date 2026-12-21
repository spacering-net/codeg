/**
 * Which conversation tabs hold messages queued to send, or one being sent —
 * kept outside React
 * because the queue itself is only the tab view's component state
 * (`useMessageQueue`), and a host that closes tabs on its own (the phone's
 * "keep the last few open") must not close one with work still waiting in
 * it: the queue would go with the view.
 */

const queued = new Map<string, number>()
const listeners = new Set<() => void>()

/** The tab view's queue length (plus one while a send is in flight), as it
 *  changes; 0 when it unmounts. */
export function reportTabQueuedWork(tabId: string, length: number): void {
  const before = queued.get(tabId) ?? 0
  if (length > 0) queued.set(tabId, length)
  else queued.delete(tabId)
  if (before !== length) for (const listener of [...listeners]) listener()
}

export function tabHasQueuedWork(tabId: string): boolean {
  return (queued.get(tabId) ?? 0) > 0
}

export function subscribeTabQueuedWork(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Test-only. */
export function __resetTabQueuedWorkForTests(): void {
  queued.clear()
  listeners.clear()
}
