"use client"

import { createContext, useContext } from "react"

import type { AgentType } from "@/lib/types"

/**
 * The agent and conversation a thread belongs to, for the few parts that
 * need them below the list (the reset line under a turn that hit a usage
 * limit). Nulls where a transcript is drawn without them.
 */
export interface TurnAgent {
  agentType: AgentType | null
  conversationId: number | null
}

const TurnAgentContext = createContext<TurnAgent>({
  agentType: null,
  conversationId: null,
})

export const TurnAgentProvider = TurnAgentContext.Provider

export function useTurnAgent(): TurnAgent {
  return useContext(TurnAgentContext)
}
