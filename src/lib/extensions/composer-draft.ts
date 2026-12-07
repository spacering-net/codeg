/**
 * The one way extension UI puts text into a composer (plan deltas D51): the
 * `draftMessage` host action of a declarative panel, and the like. It only
 * fills the composer; it never sends.
 *
 * Composers subscribe (the conversation view does, X3) and take a request
 * whose target is theirs. A request nobody takes is dropped: there is no
 * queue, so a later composer never receives a stale draft.
 */

/** Which composer a draft is for. */
export type ComposerDraftTarget =
  /** The composer of the conversation the window shows now. */
  | { kind: "active" }
  /** A given conversation's composer (its database id). */
  | { kind: "conversation"; conversationId: number }

export interface ComposerDraftRequest {
  target: ComposerDraftTarget
  text: string
  /** What asked for it, e.g. an extension instance id; for logs only. */
  source?: string
}

/** Returns `true` when this composer took the request. */
export type ComposerDraftListener = (request: ComposerDraftRequest) => boolean

const listeners = new Set<ComposerDraftListener>()

/**
 * Ask a composer to show `text` as its draft. Answers whether one took it.
 * Listeners are asked newest first, so the most recently mounted composer of
 * the active conversation wins.
 */
export function requestComposerDraft(
  target: ComposerDraftTarget,
  text: string,
  source?: string
): boolean {
  const request: ComposerDraftRequest = source
    ? { target, text, source }
    : { target, text }
  const ordered = [...listeners].reverse()
  for (const listener of ordered) {
    try {
      if (listener(request)) return true
    } catch (error) {
      console.error("[Extensions] composer draft listener failed:", error)
    }
  }
  return false
}

/** Take draft requests; returns the unsubscribe. */
export function subscribeComposerDraft(
  listener: ComposerDraftListener
): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Test-only: drop every listener. */
export function __resetComposerDraftForTests(): void {
  listeners.clear()
}
