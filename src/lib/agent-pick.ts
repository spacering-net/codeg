import type { AgentType } from "@/lib/types"

// A task's agent — its config's `agent_type`, a template's, the task
// settings' `default_agent_type` — is one pick naming the agent and its
// account together: `kind@slug`, or the bare kind for the default account.

/** The agent a pick names, without its account: what icons, labels, option
 *  probes and the slash commands go by. Mirrors `agent_pick_kind`. */
export function agentPickKind(pick: AgentType): AgentType {
  const at = pick.indexOf("@")
  return at === -1 ? pick : pick.slice(0, at)
}

/** An agent and its account kept side by side (a folder's default agent) as
 *  one pick: the account when it is one of that agent's, else the agent's
 *  default one. Mirrors `stored_agent_pick`. */
export function storedAgentPick(
  agentType: AgentType | null | undefined,
  agentInstance: string | null | undefined
): AgentType | null {
  if (!agentType) return null
  return agentInstance && agentPickKind(agentInstance) === agentType
    ? agentInstance
    : agentType
}
