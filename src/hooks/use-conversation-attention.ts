"use client"

import { useCallback, useMemo, useSyncExternalStore } from "react"

import { useOptionalConnectionStore } from "@/contexts/acp-connections-context"
import {
  withStops,
  withUnanswered,
  type AttentionKind,
} from "@/lib/conversation-attention"
import {
  useStoppedConversations,
  useStopPhase,
} from "@/stores/conversation-stops-store"
import {
  useHasUnansweredQuestion,
  useUnansweredQuestions,
} from "@/stores/unanswered-questions-store"

const NO_SUBSCRIPTION = () => () => {}

/**
 * Every conversation parked on the user, as one reference-stable index.
 *
 * For a surface that marks a whole LIST (the sidebar, a folder header's count).
 * Subscribe ONCE here and hand each row the value it needs — subscribing per
 * row would add a store subscription to every visible conversation, and one
 * prompt would then re-render the entire list.
 *
 * `null` when nothing is known and nothing marked: outside
 * `AcpConnectionsProvider` (the activity gallery, component tests).
 */
export function useConversationAttentionIndex(): ReadonlyMap<
  number,
  AttentionKind
> | null {
  const store = useOptionalConnectionStore()
  const subscribe = useCallback(
    (onChange: () => void) =>
      store ? store.subscribeAttention(onChange) : () => {},
    [store]
  )
  const getSnapshot = useCallback(() => store?.getAttention() ?? null, [store])
  const requests = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  const stops = useStoppedConversations()
  const asking = useUnansweredQuestions()
  return useMemo(
    () => withUnanswered(withStops(requests, stops), asking),
    [requests, stops, asking]
  )
}

/**
 * What one conversation waits for the user with, or `null` when it doesn't.
 *
 * Reads the same index as the sidebar, keyed by the persisted conversation id,
 * so a tab and its sidebar row can never disagree — including when the prompt
 * is raised by an agent it started, which the index attributes to the
 * conversation that did. The snapshot is a primitive, so a change re-renders only the
 * component whose own mark moved. For a few marks at a time (the tab strip); a
 * long list should read {@link useConversationAttentionIndex} once instead.
 */
export function useAwaitingAnswer(
  conversationId: number | null | undefined
): AttentionKind | null {
  const store = useOptionalConnectionStore()
  const subscribe = useCallback(
    (onChange: () => void) =>
      store && conversationId != null
        ? store.subscribeAttention(onChange)
        : NO_SUBSCRIPTION(),
    [store, conversationId]
  )
  const getSnapshot = useCallback(
    () =>
      store && conversationId != null
        ? (store.getAttention().get(conversationId) ?? null)
        : null,
    [store, conversationId]
  )
  const request = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  const stop = useStopPhase(conversationId ?? null)
  const asks = useHasUnansweredQuestion(conversationId ?? null)
  if (request) return request
  if (stop === "asking") return "source"
  return asks ? "question" : null
}
