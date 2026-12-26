/**
 * Starting a conversation with an agent from another window: the agents page's
 * "New conversation with it". The workspace's `NewConversationBridge` takes it.
 */

import { coerceAgentType } from "@/lib/delegation-card"
import type { AgentType } from "@/lib/types"
import { workspaceRequest } from "@/lib/workspace-request"

const request = workspaceRequest<AgentType>({
  channel: "codeg:new-conversation",
  command: "open_new_conversation",
  event: "workspace://new-conversation",
  field: "agentType",
  param: "newConversation",
  accept: coerceAgentType,
})

/** A new conversation with `agentType`, in the workspace. */
export const openNewConversation = request.send

export const takeNewConversationFromAddress = request.takeFromAddress

export const listenNewConversation = request.listen
