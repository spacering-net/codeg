import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { hasTrustRecords } from "../sections/trust"
import type { AgentState } from "./agent-row"
import { hasDefaults } from "./defaults"

/** The parts of an agent's settings, in the one order every layout has. */
export const AGENT_TABS = [
  "version",
  "sources",
  "defaults",
  "instructions",
  "tools",
  "trust",
  "advanced",
] as const

export type AgentTab = (typeof AGENT_TABS)[number]

type Facts = Pick<AcpAgentInfo, "system_instructions_file_path">

const APPLIES: Partial<
  Record<AgentTab, (kind: AgentType, facts: Facts) => boolean>
> = {
  defaults: (kind) => hasDefaults(kind),
  instructions: (_, facts) => Boolean(facts.system_instructions_file_path),
  trust: (kind) => hasTrustRecords(kind),
}

/** The ones there is something in for this agent. */
export function agentTabsFor(kind: AgentType, facts: Facts): AgentTab[] {
  return AGENT_TABS.filter((tab) => APPLIES[tab]?.(kind, facts) ?? true)
}

/** The one with something to do in it: about its program before what it runs
 *  on. `null`: there is nothing to do, or it isn't known yet. */
export function firstTabFor({
  program,
  problem,
}: Pick<AgentState, "program" | "problem">): AgentTab | null {
  if (program && program.type !== "checking") return "version"
  return problem ? "sources" : null
}
