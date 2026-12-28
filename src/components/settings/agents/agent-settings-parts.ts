import type { ReactNode } from "react"

import type { AgentType } from "@/lib/types"

/** Bringing every agent in use to its newer version at once. */
export interface UpgradeAll {
  /** How many there are to upgrade, or left of those that are being. */
  count: number
  /** `null` while they are being upgraded. */
  start: (() => void) | null
}

/**
 * The seam between the agents page (`AcpAgentSettings`), which holds every
 * piece of its state, and the layout that arranges it: the desktop's list
 * with the settings of one agent in a drawer beside it (the default), or the
 * phone's, one level to a screen (`components/mobile/settings/agents/`). A
 * layout only places these parts.
 */
export interface AgentSettingsParts {
  /** The agents are on their way: a layout shows that alone. */
  loading: boolean
  /** Why they couldn't be read. */
  error: ReactNode
  /** The agents there are, in their order. */
  agents: readonly { agentType: AgentType; name: string }[]
  /** The page's title and its buttons. */
  toolbar: ReactNode
  /** What those buttons do, for a layout with a header of its own. */
  recheckAll: () => void
  rechecking: boolean
  addCustomAgent: () => void
  /** `null`: there is nothing newer for any of them. */
  upgradeAll: UpgradeAll | null
  /** The agents' rows, for whatever width they are given. */
  list: ReactNode
  selected: AgentType | null
  /** Opens an agent's settings; `null` closes them. Asks first when text in
   *  the open ones isn't saved. */
  select: (agentType: AgentType | null) => void
  /** The settings of the agent last selected, sized to fill a bounded host;
   *  they are still there while a layout closes them. */
  detail: { agentType: AgentType; name: string; content: ReactNode } | null
  /** Rendered once by every layout. */
  dialogs: ReactNode
}

/** Lays the parts out with `render`. A component of its own, so that what
 *  `render` returns sits under the page as one element. */
export function AgentSettingsLayout({
  parts,
  render,
}: {
  parts: AgentSettingsParts
  render: (parts: AgentSettingsParts) => ReactNode
}): ReactNode {
  return render(parts)
}
