// Requests: fetch generations, the older page in flight, and the predicate
// the detail hook shares with `fetchDetail`.

import type { ConversationRuntimeSession } from "@/stores/conversation-runtime/shape"

// Per-conversation fetch-generation counter, one for the conversation row and
// one for its transcript. Each load bumps its counter; an outstanding load
// captures the value it was issued with and drops its answer if the counter
// has moved on. Closes the stale-response-overwrite and
// resurrection-after-remove races. Cells are kept indefinitely (small int per
// conversation).
export const fetchGeneration = new Map<number, number>()
export const transcriptGeneration = new Map<number, number>()

export function bumpGeneration(
  generations: Map<number, number>,
  conversationId: number
): number {
  const next = (generations.get(conversationId) ?? 0) + 1
  generations.set(conversationId, next)
  return next
}

export function isLatestGeneration(
  generations: Map<number, number>,
  conversationId: number,
  generation: number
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
