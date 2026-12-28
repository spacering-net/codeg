"use client"

import { createContext, useContext } from "react"

import { conversationSourceOf } from "@/components/agents/source-picker/source-choices"
import type { AgentInstanceId, ItemId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/**
 * The agent and conversation a thread belongs to, for the few parts that
 * need them below the list (a sub-agent's card, the reset line under a turn
 * that hit a usage limit). Nulls where a transcript is drawn without them.
 */
export interface TurnAgent {
  /** In a row of the thread, the agent the row is of (`RowAgent`). */
  agentType: AgentType | null
  conversationId: number | null
  /** The source that keeps the native session the item `itemId` is in. */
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
 *  is read, as the read takes it: absent for the agent's own settings. */
export function childAccountOf(
  thread: TurnAgent,
  itemId: ItemId,
  kind: AgentType
): AgentInstanceId | undefined {
  const source = conversationSourceOf(kind, thread.accountOf?.(itemId))
  return source === kind ? undefined : source
}
