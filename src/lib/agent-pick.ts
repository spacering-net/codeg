import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

// A task's agent (its config's `agent_type`, a template's, the task settings'
// `default_agent_type`) is one text naming the agent and the source fixed for
// it: the bare kind is picked by the rules, `kind@own` the kind's own
// settings, `kind@slug` another source.

/** What names the kind's own settings in a pick; no source has this slug. */
const OWN_SLUG = "own"

/** The agent a pick names, without its source: what icons, labels, option
 *  probes and the slash commands go by. */
export function agentPickKind(pick: AgentType): AgentType {
  const at = pick.indexOf("@")
  return at === -1 ? pick : pick.slice(0, at)
}

/** The source a pick fixes; `null`: picked by the rules. */
export function agentPickSource(pick: AgentType): AgentInstanceId | null {
  const kind = agentPickKind(pick)
  if (pick === kind) return null
  return pick === `${kind}@${OWN_SLUG}` ? kind : pick
}

/** The pick of `kind` on `source` (`null`, or another agent's: by the
 *  rules). */
export function agentPickOf(
  kind: AgentType,
  source: AgentInstanceId | null | undefined
): AgentType {
  if (!source || parseAgentInstanceId(source)?.kind !== kind) return kind
  return source === kind ? `${kind}@${OWN_SLUG}` : source
}
