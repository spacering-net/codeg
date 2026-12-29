// Requests: fetch generations, what is in flight, how a failed transcript load
// is told, and the predicate the detail hook shares with `fetchDetail`.

import type { ItemId } from "@/lib/agent-contract"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { isUnsupportedCommandError } from "@/lib/harness/errors"
import type {
  ConversationRuntimeSession,
  TranscriptFailure,
} from "@/stores/conversation-runtime/shape"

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

/** The history load per conversation that has no answer yet, by its
 *  generation. */
export const historyLoads: Generations = new Map()

/** Whether the conversation's history is on its way. */
export function historyIsLoading(conversationId: number): boolean {
  const load = historyLoads.get(conversationId)
  return (
    load !== undefined &&
    isLatestGeneration(transcriptGeneration, conversationId, load)
  )
}

/** What a failed transcript load is recorded as. A remote host's "no such
 *  command" reaches the page as the bare status: the proxy can't read the
 *  body, where a missing conversation's 404 has one of Codeg's own. */
export function transcriptFailureOf(error: unknown): TranscriptFailure {
  const appError = extractAppCommandError(error)
  const unknownThere =
    appError?.code === "network_error" &&
    /^Remote returned HTTP 404\b/.test(appError.message)
  return {
    unsupported: unknownThere || isUnsupportedCommandError(error),
    message: toErrorMessage(error),
  }
}

// The older page in flight per conversation (at most one: paging is
// single-flight), resolving to whether it was prepended. Lets a jump that has
// to page through several windows wait out a page the near-top trigger issued
// instead of giving up on it.
export const olderPageRequests = new Map<number, Promise<boolean>>()

/** The items still to be read whole per conversation: what is asked for while
 *  one read is out goes with the next. */
export const itemRequests = new Map<number, Set<ItemId>>()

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
