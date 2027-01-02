"use client"

import { useCallback, useEffect, useMemo } from "react"

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type AgentOption,
  type AgentSwitchOptions,
  type SettledMessage,
  type SwitchStart,
} from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import {
  changeAgentPick,
  pickAgent,
  readAgentOptions,
  settleConversationAgent,
  takeAgentPickBack,
  useConversationSource,
  useConversationSourceStore,
  type AgentPickChange,
  type AgentPicked,
  type PickAgentInput,
} from "@/stores/conversation-source-store"

/** Another agent picked for the conversation's next message. */
export interface PendingAgent {
  agent: AgentType
  /** Which of its sources; `null` until that is known, right after the
   *  pick. */
  instance: AgentInstanceId | null
  /** What the user set for it, here or for all new conversations of the
   *  agent, and only that. What it starts with else is in `option`. */
  model: string | null
  start: SwitchStart | null
  /** How the conversation would go on there; `null` until it is read. */
  option: AgentOption | null
  /** Shown already, but not kept by the backend yet. */
  saving: boolean
}

export interface ConversationAgents {
  /** Where the next message goes: whose name, settings, commands and sources
   *  the composer shows. */
  composerAgent: AgentType
  /** Whose session the conversation is in: what runs, or ran last. */
  sessionAgent: AgentType
  /** The composer's agent while it isn't the session's; else `null`. */
  pending: PendingAgent | null
  /** What there is to pick: `undefined` until it is read, `null` where the
   *  backend doesn't switch agents. */
  options: AgentSwitchOptions | null | undefined
  /** Reads it, or reads it again: as the list opens, or an agent was set up. */
  readOptions: () => void
  /** Has the next message go to another agent; the session's own takes the
   *  pick back. Never rejects. */
  pick: (input: PickAgentInput) => Promise<AgentPicked>
  /** Changes what the pending agent starts with. */
  change: (change: AgentPickChange) => Promise<AgentPicked>
  takeBack: () => Promise<AgentPicked>
  /** The source a message went to of which nobody knows whether it arrived.
   *  Until `settle` nothing may be sent, by itself or by the user. */
  unsettled: AgentInstanceId | null
  /** `true`: the conversation goes on there. `false`: with the agent before;
   *  the message is the user's again and the answer, unless somebody was first.
   *  Rejects when it couldn't be kept. */
  settle: (goesOn: boolean) => Promise<SettledMessage | null>
}

const NO_CONVERSATION: AgentPicked = { type: "replaced" }

function kindOf(id: AgentInstanceId | undefined): AgentType | null {
  return (id && parseAgentInstanceId(id)?.kind) || null
}

/**
 * The two agents of an open conversation, and changing the one its next
 * message goes to. The same on every surface that shows it: they read one
 * store. `rowAgent` is the agent its row names, or a draft's
 * (`conversationId` `null`), which is both until the conversation is read.
 */
export function useConversationAgents(
  conversationId: number | null,
  rowAgent: AgentType
): ConversationAgents {
  const read = useConversationSource(conversationId)
  const wish = useConversationSourceStore((s) =>
    conversationId === null ? undefined : s.wishes[conversationId]
  )
  const options = useConversationSourceStore((s) =>
    conversationId === null ? null : s.agentOptions[conversationId]
  )

  const sessionAgent = kindOf(read?.instance) ?? rowAgent
  const next = read?.next
  const composerAgent = wish
    ? (wish.agent ?? sessionAgent)
    : (kindOf(next?.instance) ?? sessionAgent)

  const pending = useMemo<PendingAgent | null>(() => {
    if (composerAgent === sessionAgent) return null
    const of = wish ?? next
    return {
      agent: composerAgent,
      instance: of?.instance ?? null,
      model: of?.model ?? null,
      start: of?.start ?? null,
      option:
        options?.agents?.find((option) => option.agent === composerAgent) ??
        null,
      saving: wish !== undefined,
    }
  }, [composerAgent, next, options, sessionAgent, wish])

  const readOptions = useCallback(() => {
    if (conversationId !== null) void readAgentOptions(conversationId)
  }, [conversationId])
  // What it starts with is shown wherever the pick is, one made elsewhere too.
  const missing = pending !== null && options === undefined
  useEffect(() => {
    if (missing) readOptions()
  }, [missing, readOptions])

  const takeBack = useCallback(
    async () =>
      conversationId === null
        ? NO_CONVERSATION
        : takeAgentPickBack(conversationId),
    [conversationId]
  )
  const pick = useCallback(
    async (input: PickAgentInput) => {
      if (conversationId === null) return NO_CONVERSATION
      return input.agent === sessionAgent
        ? takeAgentPickBack(conversationId)
        : pickAgent(conversationId, input)
    },
    [conversationId, sessionAgent]
  )
  const change = useCallback(
    async (changed: AgentPickChange) =>
      conversationId === null
        ? NO_CONVERSATION
        : changeAgentPick(conversationId, changed),
    [conversationId]
  )
  const settle = useCallback(
    async (goesOn: boolean) =>
      conversationId === null
        ? null
        : settleConversationAgent(conversationId, goesOn),
    [conversationId]
  )

  const unsettled = read?.unsettled ?? null
  return useMemo(
    () => ({
      composerAgent,
      sessionAgent,
      pending,
      options,
      readOptions,
      pick,
      change,
      takeBack,
      unsettled,
      settle,
    }),
    [
      composerAgent,
      sessionAgent,
      pending,
      options,
      readOptions,
      pick,
      change,
      takeBack,
      unsettled,
      settle,
    ]
  )
}
