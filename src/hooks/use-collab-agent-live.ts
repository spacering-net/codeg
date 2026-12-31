import { useMemo } from "react"

import { useOpenRequests } from "@/components/chat/connection-blocking-prompts"
import { usePausedUntil } from "@/hooks/use-paused-until"
import { blockingPrompts, type BlockingPrompts } from "@/lib/blocking-prompts"
import {
  collabAgentIsAtWork,
  type CollabAgent,
  type CollabAgentStatus,
} from "@/lib/collab"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

export interface CollabAgentLive {
  status: CollabAgentStatus | null
  /** What it waits for the user with, answered on its own connection. */
  prompts: BlockingPrompts | null
  /** When it goes on by itself, while a usage limit holds it. */
  pausedUntil: string | null
}

/**
 * How an agent stands right now. The tree says it, a moment late; what it asks
 * is on its own transcript, which this window follows while it works
 * (`AgentConnections`), so a card goes the moment it is answered.
 */
export function useCollabAgentLive(agent: CollabAgent | null): CollabAgentLive {
  const working = agent !== null && collabAgentIsAtWork(agent)
  const conversationId = working ? agent.conversation_id : null
  const connectionId = agent?.connection_id ?? null
  const requests = useOpenRequests(conversationId)
  // Whether "no open request" is known, or only not known yet.
  const followed = useConversationRuntimeStore(
    (state) =>
      conversationId !== null &&
      connectionId !== null &&
      state.byConversationId.get(conversationId)?.transcript?.connectionId ===
        connectionId
  )
  const prompts = useMemo(
    () =>
      connectionId !== null ? blockingPrompts(requests, conversationId) : null,
    [connectionId, requests, conversationId]
  )
  const pausedUntil = usePausedUntil(
    agent?.status === "waiting_for_limit" ? conversationId : null
  )
  const status =
    agent === null
      ? null
      : prompts
        ? "waiting_for_user"
        : agent.status === "waiting_for_user" && followed
          ? "running"
          : agent.status
  return { status, prompts, pausedUntil }
}
