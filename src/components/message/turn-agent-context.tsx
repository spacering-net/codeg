"use client"

import { createContext, useContext } from "react"

import { instanceOf } from "@/components/agents/instance-picker/instance-choices"
import type { AgentInstanceId, ItemId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/**
 * The agent and conversation a thread belongs to, for the few parts that
 * need them below the list (the reset line under a turn that hit a usage
 * limit). Nulls where a transcript is drawn without them.
 */
export interface TurnAgent {
  agentType: AgentType | null
  conversationId: number | null
  /** The account that keeps the native session the item `itemId` is in. */
  accountOf?: (itemId: ItemId) => AgentInstanceId | null
}

const TurnAgentContext = createContext<TurnAgent>({
  agentType: null,
  conversationId: null,
})

export const TurnAgentProvider = TurnAgentContext.Provider

export function useTurnAgent(): TurnAgent {
  return useContext(TurnAgentContext)
}

/** Where the session of a sub-agent of `kind` that the call `itemId` started
 *  is read, as the read takes it: absent for the agent's default account. */
export function childAccountOf(
  thread: TurnAgent,
  itemId: ItemId,
  kind: AgentType
): AgentInstanceId | undefined {
  const account = instanceOf(kind, thread.accountOf?.(itemId))
  return account === kind ? undefined : account
}
