import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { hasTrustRecords } from "../sections/trust"
import type { AgentRowState } from "./agent-row"
import { hasDefaults } from "./defaults"

/** The parts of an agent's settings, in the one order every layout has. */
export const AGENT_TABS = [
  "sources",
  "defaults",
  "instructions",
  "tools",
  "trust",
  "installation",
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

/** The one an agent opens at: its installation while that is what there is to
 *  do something about, else what it runs on. */
export function firstTabFor(state: AgentRowState): AgentTab {
  switch (state.type) {
    case "installing":
    case "removing":
    case "not_installed":
    case "too_old":
    case "broken":
      return "installation"
    default:
      return "sources"
  }
}
