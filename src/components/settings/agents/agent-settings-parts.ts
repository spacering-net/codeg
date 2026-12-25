import type { ReactNode } from "react"

import {
  readinessStatus,
  type ReadinessStatus,
} from "@/components/agents/readiness-row"
import type { ReadinessFix, ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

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
  /** Runs the fix an agent's row offers (`AgentListItem.fix`). */
  fix: (agentType: AgentType) => void
  reorder: AgentSettingsReorder
  /** The selected agent's details — its header, its sections and the one
   *  save bar — sized to fill a bounded host (`h-full`); `null` with none. */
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

/** A row's state: its default instance's readiness, or none yet. */
export type AgentListStatus = ReadinessStatus | "unchecked"

/** The one fix a row offers, as its button reads. */
export interface AgentListFix {
  fix: ReadinessFix
  label: string
}

/** One agent's row in a list. */
export interface AgentListItem {
  agent: AcpAgentInfo
  agentType: AgentType
  name: string
  enabled: boolean
  /** It is being checked again (its readiness, or the overview's checks):
   *  its "Refresh check" waits. */
  checking: boolean
  /** Its readiness, or that it is being detected. */
  status: AgentListStatus
  /** `status` as its badge reads. */
  statusLabel: string
  /** The badge's colours: the status's, or muted while it is disabled. */
  toneClass: string
  /** The default instance's snapshot, once one came. */
  readiness: ReadinessSnapshot | null
  /** The fix its status offers (`AgentSettingsParts.fix` runs it). */
  fix: AgentListFix | null
  /** That fix is running. */
  fixBusy: boolean
  /** Its settings hold changes not saved yet. */
  dirty: boolean
}

/** Whether the snapshot is of an agent that is on: one that is off reads
 *  turned off or not installed, whatever else is known of it. */
export function readsTurnedOn(snapshot: ReadinessSnapshot): boolean {
  const { launch } = snapshot
  if (launch.type !== "blocked") return true
  return (
    launch.reason !== "disabled" &&
    launch.reason !== "not_installed" &&
    launch.reason !== "unknown"
  )
}

/** The badge colours of each state. */
export function readinessToneClass(
  status: AgentListStatus,
  enabled: boolean
): string {
  if (!enabled || status === "disabled") {
    return "border-muted-foreground/30 bg-muted/30 text-muted-foreground"
  }
  switch (status) {
    case "ready":
      return "border-green-500/40 bg-green-500/10 text-green-600 dark:text-green-400"
    case "install_failed":
    case "broken":
      return "border-red-500/40 bg-red-500/10 text-red-500"
    case "needs_sign_in":
    case "too_old":
    case "needs_runtime":
      return "border-yellow-500/40 bg-yellow-500/10 text-yellow-600 dark:text-yellow-400"
    case "checking":
    case "installing":
      return "border-blue-500/40 bg-blue-500/10 text-blue-600 dark:text-blue-400"
    default:
      return "border-muted-foreground/30 bg-muted/30 text-muted-foreground"
  }
}

/**
 * An agent's row, from its default instance's readiness snapshot. The row
 * reads the snapshot's launch and install state only, so a sign-in Codeg
 * can't tell (`auth: "unknown"`) never reads as signed out.
 */
export function agentListItem({
  agent,
  snapshot,
  loaded,
  checking,
  enabled,
  dirty,
  fixBusy,
  labels,
}: {
  agent: AcpAgentInfo
  /** The default instance's snapshot, if one came. */
  snapshot: ReadinessSnapshot | null
  /** The readiness list came back: no snapshot now means none. */
  loaded: boolean
  /** It is being checked again; its status stays the snapshot's. */
  checking: boolean
  enabled: boolean
  dirty: boolean
  fixBusy: boolean
  labels: {
    status: (status: AgentListStatus) => string
    /** A fix's button text; `null` for a fix the row can't offer. */
    fix: (fix: ReadinessFix) => string | null
  }
}): AgentListItem {
  const status: AgentListStatus = snapshot
    ? readinessStatus(snapshot)
    : loaded
      ? "unchecked"
      : "checking"
  const fixLabel = snapshot?.fix ? labels.fix(snapshot.fix) : null
  return {
    agent,
    agentType: agent.agent_type,
    name: agent.name,
    enabled,
    checking,
    status,
    statusLabel: labels.status(status),
    toneClass: readinessToneClass(status, enabled),
    readiness: snapshot,
    fix:
      snapshot?.fix && fixLabel && status !== "ready" && status !== "checking"
        ? { fix: snapshot.fix, label: fixLabel }
        : null,
    fixBusy,
    dirty,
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
