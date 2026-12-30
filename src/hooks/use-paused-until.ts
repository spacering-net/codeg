"use client"

import {
  useConversationStopsStore,
  useStopPhase,
  waitsUntil,
} from "@/stores/conversation-stops-store"

/** When a conversation that a usage limit stopped goes on by itself, kept
 *  current while mounted; `null` for one that doesn't wait. */
export function usePausedUntil(conversationId: number | null): string | null {
  // Has the stops read, and again as they change.
  useStopPhase(conversationId)
  return useConversationStopsStore((state) =>
    conversationId === null ? null : waitsUntil(state.listed[conversationId])
  )
}
