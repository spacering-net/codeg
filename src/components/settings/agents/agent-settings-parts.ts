import type { ReactNode } from "react"

import type { AcpAgentInfo, AgentType, CheckStatus } from "@/lib/types"

/**
 * The seam between the agents page (`AcpAgentSettings`), which holds every
 * piece of its state, and the layout that arranges it: the desktop's list
 * beside the details (`AgentSettingsSplitLayout`, the default), or the
 * phone's list and details one screen at a time
 * (`components/mobile/settings/agents/`). A layout only places these parts;
 * whatever it shows or hides, the page's drafts, checks and dialogs live on.
 */
export interface AgentSettingsParts {
  /** The agents are being (re)loaded: a layout shows that alone, and the
   *  parts below describe what was there before. */
  loading: boolean
  /** The page's title, its description and "Add custom agent". */
  toolbar: ReactNode
  /** What the toolbar's "Add custom agent" does. */
  addCustomAgent: () => void
  /** Why the agents could not be loaded, if they could not. */
  error: ReactNode | null
  /** The agents, in their order. */
  list: AgentListItem[]
  /** A callback ref for the list's scroll container: the page brings the
   *  selected agent into view in it (uncontrolled selection only). */
  listContainer: (element: HTMLDivElement | null) => void
  selected: AgentType | null
  select: (agentType: AgentType) => void
  /** Checks an agent again, from scratch. */
  recheck: (agentType: AgentType) => void
  reorder: AgentSettingsReorder
  /** The selected agent's details — its header, scrolling body and save
   *  bars — sized to fill a bounded host (`h-full`); `null` with none. */
  detail: ReactNode | null
  /** Every dialog of the page; whichever layout is shown renders them. */
  dialogs: ReactNode
}

/**
 * Dragging the agents into a new order (motion's `Reorder`): the list
 * previews each move as a row passes another, and the order is saved when
 * the drag ends.
 */
export interface AgentSettingsReorder {
  /** The `Reorder.Group`'s values, in the list's order. */
  agents: AcpAgentInfo[]
  /** The group's `onReorder`: shows the order a drag has reached. */
  preview: (next: AcpAgentInfo[]) => void
  /** Saving an order: the handles are disabled meanwhile. */
  busy: boolean
  /** The agent being dragged. */
  dragging: AgentType | null
  /** A drag started (with the agent), or none is under way (`null`). */
  setDragging: (agentType: AgentType | null) => void
  /** A drag ended: saves the order it reached, if it moved anything. */
  commit: () => void
}

export type AgentListStatus = CheckStatus | "unchecked" | "checking"

/** One agent's row in a list. */
export interface AgentListItem {
  agent: AcpAgentInfo
  agentType: AgentType
  name: string
  enabled: boolean
  /** Its checks are running. */
  checking: boolean
  /** Its checks' overall result, or that they run. */
  status: AgentListStatus
  /** `status` as its badge reads. */
  statusLabel: string
  /** The badge's colours: the status's, or muted while it is disabled. */
  toneClass: string
}

/** An agent's row: its checks' summary as a badge, muted while the agent
 *  is disabled. */
export function agentListItem({
  agent,
  summary,
  checking,
  enabled,
  uncheckedLabel,
}: {
  agent: AcpAgentInfo
  /** Its checks summarized (`summarizeChecks`). */
  summary: CheckStatus | "unchecked"
  checking: boolean
  enabled: boolean
  /** The "unchecked" badge's text. */
  uncheckedLabel: string
}): AgentListItem {
  const status: AgentListStatus = checking ? "checking" : summary
  const statusLabel =
    status === "unchecked"
      ? uncheckedLabel
      : status === "checking"
        ? "Checking"
        : status.toUpperCase()
  const toneClass = !enabled
    ? "border-muted-foreground/30 bg-muted/30 text-muted-foreground"
    : status === "pass"
      ? "border-green-500/40 bg-green-500/10 text-green-600 dark:text-green-400"
      : status === "fail"
        ? "border-red-500/40 bg-red-500/10 text-red-500"
        : status === "warn"
          ? "border-yellow-500/40 bg-yellow-500/10 text-yellow-600 dark:text-yellow-400"
          : status === "checking"
            ? "border-blue-500/40 bg-blue-500/10 text-blue-600 dark:text-blue-400"
            : "border-muted-foreground/30 bg-muted/30 text-muted-foreground"
  return {
    agent,
    agentType: agent.agent_type,
    name: agent.name,
    enabled,
    checking,
    status,
    statusLabel,
    toneClass,
  }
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
