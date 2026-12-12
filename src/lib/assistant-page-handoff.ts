/**
 * Browser → personal assistant handoff.
 *
 * The conversation handoff (`session-attachment-events.ts`) targets a tab: a
 * conversation composer listens for the event by its `tabId`. An assistant's
 * composer is not a tab — the Assistants page mounts exactly one box for the
 * assistant it shows. So the box registers itself here while it is mounted,
 * and the browser toolbar asks this module whether there is somewhere to
 * deliver, instead of guessing from the route and a bot id.
 *
 * Registration is the availability signal: a mounted box means the page (and
 * therefore its composer) is showing, and a delivery lands in that box. No
 * listener means the browser control stays disabled with an honest hint.
 */

export interface AssistantPageHandoff {
  label: string
  /** The block the assistant reads; the backend already capped it and headed
   *  it as page data, not instructions. */
  text: string
  /** Names the page for the assistant. */
  uri: string
  /** A picture of what was handed over, through the ordinary image path. */
  image?: File
}

type Acceptor = (handoff: AssistantPageHandoff) => void

let acceptor: Acceptor | null = null
const listeners = new Set<() => void>()

function notify(): void {
  for (const listener of listeners) listener()
}

/** Register the mounted assistant composer as the handoff's destination.
 *  Returns the unregister function (an effect cleanup). */
export function registerAssistantPageHandoff(fn: Acceptor): () => void {
  acceptor = fn
  notify()
  return () => {
    if (acceptor === fn) {
      acceptor = null
      notify()
    }
  }
}

/** Whether an assistant composer is mounted and can take a handoff. */
export function canSendPageToAssistant(): boolean {
  return acceptor !== null
}

/** Deliver synchronously; false when no box is mounted. */
export function sendPageToAssistant(handoff: AssistantPageHandoff): boolean {
  if (!acceptor) return false
  acceptor(handoff)
  return true
}

/** Subscription for `useSyncExternalStore` in the browser toolbar. */
export function subscribeAssistantPageHandoff(
  listener: () => void
): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}
