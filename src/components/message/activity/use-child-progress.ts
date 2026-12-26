"use client"

import { useCallback } from "react"

import {
  progressFromItems,
  progressKey,
  type StepProgress,
} from "@/lib/activity/progress"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"
import type { ConversationRuntimeState } from "@/stores/conversation-runtime/shape"
import {
  selectConversationIdByConnection,
  selectTimelineView,
} from "@/stores/conversation-runtime/selectors"

/** Last value handed out per connection, so an unchanged tally keeps its
 *  identity. Bounded like the other module-level row caches. */
const MAX_CACHED = 64
const cache = new Map<string, { key: string; value: StepProgress | null }>()

function remember(
  connectionId: string,
  key: string,
  value: StepProgress | null
) {
  cache.delete(connectionId)
  cache.set(connectionId, { key, value })
  if (cache.size > MAX_CACHED) {
    const oldest = cache.keys().next().value
    if (oldest !== undefined) cache.delete(oldest)
  }
}

/** The child's progress as the store holds it: the running turn of the
 *  conversation that shows the connection's transcript. */
function progressOf(
  state: ConversationRuntimeState,
  connectionId: string
): StepProgress | null {
  const conversationId = selectConversationIdByConnection(state, connectionId)
  if (conversationId === null) return null
  const views = selectTimelineView(state, conversationId)
  for (let i = views.length - 1; i >= 0; i -= 1) {
    if (views[i].live) return progressFromItems(views[i].items)
  }
  return null
}

/**
 * The live progress of a delegated agent's own connection, from the tool
 * calls of its running turn. Re-renders only when the tally changes: the
 * child streams text many times a second, and only its tool calls move this.
 * `null` without a connection id, while no conversation shows the
 * connection's transcript, or while the child's turn has called no tool.
 */
export function useChildProgress(
  connectionId: string | null
): StepProgress | null {
  const select = useCallback(
    (state: ConversationRuntimeState): StepProgress | null => {
      if (!connectionId) return null
      const next = progressOf(state, connectionId)
      const key = progressKey(next)
      const cached = cache.get(connectionId)
      if (cached && cached.key === key) return cached.value
      remember(connectionId, key, next)
      return next
    },
    [connectionId]
  )
  return useConversationRuntimeStore(select)
}
