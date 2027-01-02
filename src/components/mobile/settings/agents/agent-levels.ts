import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/** What the agents page's `sub` names: nothing (the agents), an agent
 *  (`<kind>`), or one of its sources (`<kind>/<source>`). */
export interface AgentLevels {
  kind: AgentType | null
  source: AgentInstanceId | null
}

/** `sub` taken apart, unchecked: whether there is such an agent or source is
 *  known once they are loaded. */
export function agentLevelsOf(sub: string | null): AgentLevels {
  if (sub === null) return { kind: null, source: null }
  const slash = sub.indexOf("/")
  if (slash === -1) return { kind: sub, source: null }
  return { kind: sub.slice(0, slash), source: sub.slice(slash + 1) }
}

/** The `sub` of one source's level. */
export function sourceSub(kind: AgentType, source: AgentInstanceId): string {
  return `${kind}/${source}`
}
