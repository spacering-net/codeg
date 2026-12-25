// Calls for `commands::conversation_move` (task B5). New calls go here, not in
// `@/lib/api`; contract types come from `@/lib/agent-contract`.
import {
  parseMovePlan,
  type AgentInstanceId,
  type MoveFacts,
  type MoveOutcome,
  type MovePlan,
  type SwitchInstanceRequest,
} from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"

/**
 * What moving the conversation to `instance` would do: the facts read now
 * and the plan they give. An ineligible conversation answers a `refuse`
 * plan with the reason (background work included, to ask before stopping
 * it).
 */
export async function getConversationMoveFacts(
  conversationId: number,
  instance: AgentInstanceId
): Promise<{ facts: MoveFacts; plan: MovePlan }> {
  const answer = await getTransport().call<{
    facts: MoveFacts
    plan: unknown
  }>("conversation_move_facts", { conversationId, instance })
  return { facts: answer.facts, plan: parseMovePlan(answer.plan) }
}

/**
 * Move the conversation. Rejects with the contract's `MoveError`
 * (`ineligible`, `refused`, `stale`, `failed`).
 */
export async function switchConversationInstance(
  req: SwitchInstanceRequest
): Promise<MoveOutcome> {
  return getTransport().call<MoveOutcome>("conversation_switch_instance", {
    req,
  })
}

/** Whether the conversation is set to stay on its account: a usage limit
 *  doesn't move it. */
export async function conversationStaysOnAccount(
  conversationId: number
): Promise<boolean> {
  return getTransport().call<boolean>("conversation_stays_on_account", {
    conversationId,
  })
}

/** "Stay on this account", or its undoing. Moving the conversation by hand
 *  undoes it too. */
export async function setConversationStayOnAccount(
  conversationId: number,
  stay: boolean
): Promise<void> {
  await getTransport().call("conversation_set_stay_on_account", {
    conversationId,
    stay,
  })
}
