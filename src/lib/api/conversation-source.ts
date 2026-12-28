// Calls for `commands::conversation_source`: which of its agent's sources a
// conversation runs on (the interface's "connections"), and changing it. New
// calls go here, not in `@/lib/api`; contract types come from
// `@/lib/agent-contract`.
import {
  OUT_REASONS,
  parseConversationSource,
  type AgentInstanceId,
  type AgentSwitchOptions,
  type AgentSwitchSettled,
  type ConversationSource,
  type OutReason,
  type SwitchOption,
  type SwitchStart,
  type SwitchWhen,
} from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"

function answered(value: unknown): ConversationSource {
  const source = parseConversationSource(value)
  if (!source) throw new Error("not a conversation's source")
  return source
}

/** What the conversation runs on, and what is picked for its next message. */
export async function getConversationSource(
  conversationId: number
): Promise<ConversationSource> {
  return answered(
    await getTransport().call<unknown>("conversation_source_get", {
      conversationId,
    })
  )
}

/**
 * How the conversation would go on with each of the agent's other sources that
 * are turned on, in the order they are listed.
 */
export async function getSwitchOptions(
  conversationId: number
): Promise<SwitchOption[]> {
  const options = await getTransport().call<SwitchOption[]>(
    "source_switch_options",
    { conversationId }
  )
  const known: readonly string[] = OUT_REASONS
  return options.map((option) =>
    option.blocked && !known.includes(option.blocked)
      ? { ...option, blocked: "other" satisfies OutReason }
      : option
  )
}

/** How the conversation would go on with each of the other agents. A server
 *  from before doesn't know the question. */
export async function getAgentSwitchOptions(
  conversationId: number
): Promise<AgentSwitchOptions> {
  return getTransport().call("agent_switch_options", { conversationId })
}

/** The user's word on a message nobody knows the fate of (`unsettled`): the
 *  conversation goes on with the agent it went to, or stays with the one
 *  before. */
export async function settleAgentSwitch(
  conversationId: number,
  goesOn: boolean
): Promise<AgentSwitchSettled> {
  const { source, message } = await getTransport().call<AgentSwitchSettled>(
    "agent_switch_settle",
    { conversationId, goesOn }
  )
  return { source: answered(source), message }
}

export interface SwitchSourceInput {
  conversationId: number
  /** The one in use takes a pick for the next message back. */
  to: AgentInstanceId
  /** Kept as what `to` goes on with when it hasn't the conversation's. */
  model?: string
  when: SwitchWhen
  /** Stop the background work still running instead of refusing for it. */
  stopBackgroundWork?: boolean
  /** What another agent starts with. */
  start?: SwitchStart
}

/** Goes on with another source, at once or with the next message. */
export async function switchSource({
  conversationId,
  to,
  model,
  when,
  stopBackgroundWork,
  start,
}: SwitchSourceInput): Promise<ConversationSource> {
  return answered(
    await getTransport().call<unknown>("source_switch", {
      conversationId,
      to,
      model: model ?? null,
      when,
      stopBackgroundWork: stopBackgroundWork ?? false,
      start: start ?? null,
    })
  )
}

/** "Don't switch this conversation automatically", or its undoing. */
export async function setConversationStays(
  conversationId: number,
  stays: boolean
): Promise<void> {
  await getTransport().call("conversation_set_stays", {
    conversationId,
    stays,
  })
}
