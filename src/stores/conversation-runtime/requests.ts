// Requests: fetch generations, the older page in flight, and the predicate
// the detail hook shares with `fetchDetail`.

import type { ConversationRuntimeSession } from "@/stores/conversation-runtime/shape"

// Per-conversation fetch generation, one for the conversation row and one for
// its transcript. Each load starts a new one; an outstanding load holds the one
// it was issued with and drops its answer if that is no longer the latest.
// Closes the stale-response-overwrite and resurrection-after-remove races. It
// is also what ends a load nobody waits for any more, which over a dead network
// would go on asking. Cells are kept indefinitely (one per conversation).
export type Generations = Map<number, AbortController>
export const fetchGeneration: Generations = new Map()
export const transcriptGeneration: Generations = new Map()

/** Starts a generation, and ends the load of the one before. */
export function bumpGeneration(
  generations: Generations,
  conversationId: number
): AbortController {
  generations.get(conversationId)?.abort()
  const next = new AbortController()
  generations.set(conversationId, next)
  return next
}

/** Ends every load and forgets the generations. */
export function clearGenerations(generations: Generations): void {
  for (const generation of generations.values()) generation.abort()
  generations.clear()
}

export function isLatestGeneration(
  generations: Generations,
  conversationId: number,
  generation: AbortController
): boolean {
  return generations.get(conversationId) === generation
}

// The older page in flight per conversation (at most one: paging is
// single-flight), resolving to whether it was prepended. Lets a jump that has
// to page through several windows wait out a page the near-top trigger issued
// instead of giving up on it.
export const olderPageRequests = new Map<number, Promise<boolean>>()

/** `${conversationId}:${itemId}` of each item being read whole. */
export const itemRequests = new Set<string>()

/**
 * Whether the session holds a prompt this client sent that its transcript
 * doesn't show yet. `fetchDetail` leaves the conversation row alone meanwhile
 * (the row the send is creating may not be readable yet), and
 * `useConversationDetail` asks the same question to tell whether its
 * auto-fetch is about to run.
 */
export function sessionHoldsActiveTurns(
  session: ConversationRuntimeSession
): boolean {
  return session.optimisticTurns.length > 0
}
