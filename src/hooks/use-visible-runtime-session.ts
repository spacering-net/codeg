"use client"

import { useCallback, useState, useSyncExternalStore } from "react"
import {
  selectTimelineTurns,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
  type ConversationTimelineTurn,
} from "@/stores/conversation-runtime-store"

export interface VisibleRuntimeSessionSnapshot {
  conversationId: number
  session: ConversationRuntimeSession | null
  timelineTurns: ConversationTimelineTurn[]
}

const EMPTY_TIMELINE: ConversationTimelineTurn[] = []
const NOOP_UNSUBSCRIBE = () => {}

function createVisibleRuntimeSessionController() {
  let cached: VisibleRuntimeSessionSnapshot | null = null

  const readCurrent = (
    conversationId: number
  ): VisibleRuntimeSessionSnapshot => {
    const state = useConversationRuntimeStore.getState()
    const session = state.byConversationId.get(conversationId) ?? null
    if (
      cached !== null &&
      cached.conversationId === conversationId &&
      cached.session === session
    ) {
      return cached
    }
    const timelineTurns =
      session === null
        ? EMPTY_TIMELINE
        : selectTimelineTurns(state, conversationId)
    cached = { conversationId, session, timelineTurns }
    return cached
  }

  return {
    getSnapshot(
      conversationId: number,
      live: boolean
    ): VisibleRuntimeSessionSnapshot {
      if (
        !live &&
        cached !== null &&
        cached.conversationId === conversationId
      ) {
        return cached
      }
      return readCurrent(conversationId)
    },
    getServerSnapshot(conversationId: number): VisibleRuntimeSessionSnapshot {
      if (
        cached !== null &&
        cached.conversationId === conversationId &&
        cached.session === null &&
        cached.timelineTurns === EMPTY_TIMELINE
      ) {
        return cached
      }
      cached = {
        conversationId,
        session: null,
        timelineTurns: EMPTY_TIMELINE,
      }
      return cached
    },
  }
}

/**
 * Subscribe a conversation transcript to `useConversationRuntimeStore` only
 * while `live` is true (i.e. on screen, or feeding a visible side panel).
 *
 * While hidden (`live === false`), the hook detaches from the store completely
 * and holds its last committed snapshot so background sessions streaming at
 * full rate trigger zero React reconciliations, markdown parses or DOM writes
 * in off-screen tabs. The underlying ACP connection and runtime store keep
 * accumulating every chunk out of band; the moment `live` turns true again,
 * `getSnapshot` reads the latest session synchronously on that very render, so
 * switching back shows the caught-up transcript on the first painted frame.
 */
export function useVisibleRuntimeSession(
  conversationId: number,
  live: boolean
): VisibleRuntimeSessionSnapshot {
  const [controller] = useState(createVisibleRuntimeSessionController)

  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!live) return NOOP_UNSUBSCRIBE
      let prevSession =
        useConversationRuntimeStore
          .getState()
          .byConversationId.get(conversationId) ?? null
      return useConversationRuntimeStore.subscribe((state) => {
        const nextSession = state.byConversationId.get(conversationId) ?? null
        if (nextSession !== prevSession) {
          prevSession = nextSession
          onStoreChange()
        }
      })
    },
    [conversationId, live]
  )

  return useSyncExternalStore(
    subscribe,
    () => controller.getSnapshot(conversationId, live),
    () => controller.getServerSnapshot(conversationId)
  )
}
