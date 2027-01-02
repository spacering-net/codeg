import type { DelegationCardSource } from "@/hooks/use-delegation-card-model"
import { agentToolCall, type AgentToolCall } from "@/lib/agent-tools"
import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"

/** An agent started with `start_agent`: found in the tree by its call. */
export interface StartedAgentSource {
  parentToolUseId: string
  /** The conversation that started it. */
  conversationId: number | null
  started: AgentToolCall
}

/** A sub-agent as a message's round lists it: by the call that started it. A
 *  delegation is one from before `start_agent`. */
export type SubAgentSource = DelegationCardSource | StartedAgentSource

export function isStartedAgent(
  source: SubAgentSource
): source is StartedAgentSource {
  return "started" in source
}

/** The agent `part` started; `null` for any other call, and for one that
 *  started none. */
export function startedAgentSource(
  part: AdaptedToolCallPart,
  conversationId: number | null
): StartedAgentSource | null {
  const started = agentToolCall(part)
  if (started?.tool !== "start_agent") return null
  if (started.sessionId === null && (started.failed || !started.title)) {
    return null
  }
  return { parentToolUseId: part.toolCallId, conversationId, started }
}
