import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/** What the agents page's `sub` names: nothing (the agents), an agent
 *  (`<kind>`), or one of its accounts (`<kind>/<instance>`). */
export interface AgentLevels {
  kind: AgentType | null
  instance: AgentInstanceId | null
}

/** `sub` taken apart, unchecked: whether there is such an agent or account
 *  is known once they are loaded. */
export function agentLevelsOf(sub: string | null): AgentLevels {
  if (sub === null) return { kind: null, instance: null }
  const slash = sub.indexOf("/")
  if (slash === -1) return { kind: sub, instance: null }
  return { kind: sub.slice(0, slash), instance: sub.slice(slash + 1) }
}

/** The `sub` of one account's level. */
export function accountSub(kind: AgentType, instance: AgentInstanceId): string {
  return `${kind}/${instance}`
}
