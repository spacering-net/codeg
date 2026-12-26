// What a row of the agents list says and offers, from the agent's readiness
// and its sources. Pure, so the order of the states is written down once.

import type { Installing } from "@/components/agents/readiness-row"
import type {
  AgentInstanceId,
  KindSources,
  PickOutcome,
  ReadinessSnapshot,
  SourceSummary,
} from "@/lib/agent-contract"
import {
  accountWindows,
  findSource,
  sourceStatus,
  usageReportOf,
} from "@/lib/source-label"
import type { AcpAgentInfo, AgentType, UsageLimitsSnapshot } from "@/lib/types"
import { shownPercent } from "@/lib/usage-limits/format"

import { billingOf } from "../sources/source-view"
import { ownCliCopy, type RunningActionKind } from "./checks"
import { hasComparableVersion, isBehindRecommended } from "./versions"

/** The one thing to know about an agent now. */
export type AgentRowState =
  | { type: "installing"; install: Installing }
  | { type: "removing" }
  | { type: "not_installed" }
  | { type: "too_old" }
  /** It is there and can't be started. */
  | { type: "broken"; why: "install_failed" | "needs_runtime" | "broken" }
  | { type: "off" }
  | { type: "not_set_up" }
  | { type: "all_off" }
  | { type: "sign_in_needed" }
  | { type: "used_up"; until?: string }
  /** There are sources to use, and none may be used without the user. */
  | { type: "none_automatic" }
  /** The provider it would run on has no address for the agent. */
  | { type: "no_address" }
  | { type: "ready" }
  | { type: "checking" }

export type AgentRowTone = "good" | "warn" | "bad" | "busy" | "muted"

/**
 * The most urgent state: what keeps the agent from starting at all, then what
 * keeps a new conversation from having something to run on. An agent that is
 * off says so before anything about its sources.
 */
export function agentRowState({
  enabled,
  readiness,
  loaded,
  sources,
  usage,
  changing = null,
  now,
}: {
  enabled: boolean
  /** The agent's own snapshot, if one came. */
  readiness: ReadinessSnapshot | null
  /** The readiness list came back: no snapshot now means none. */
  loaded: boolean
  sources: KindSources | null
  usage: UsageLimitsSnapshot | null
  /** What this page does to its package now. */
  changing?: RunningActionKind | null
  now?: number
}): AgentRowState {
  const launch = readiness?.launch
  const reason = launch?.type === "blocked" ? launch.reason : null
  if (readiness?.install.type === "installing") {
    return { type: "installing", install: readiness.install }
  }
  if (changing === "uninstall_binary" || changing === "uninstall_npx") {
    return { type: "removing" }
  }
  if (changing) return { type: "installing", install: { type: "installing" } }
  if (readiness?.install.type === "failed" && launch?.type !== "ready") {
    return { type: "broken", why: "install_failed" }
  }
  if (reason === "not_installed") return { type: "not_installed" }
  if (!enabled) return { type: "off" }
  if (reason === "too_old") return { type: "too_old" }
  if (reason === "needs_runtime") return { type: "broken", why: reason }
  if (reason === "broken" || reason === "unknown") {
    return { type: "broken", why: "broken" }
  }

  const bySource = sources
    ? (pickedInVain(sources, usage, now) ?? stateOfPick(sources.next))
    : null
  if (bySource) return bySource
  if (reason === "needs_sign_in") return { type: "sign_in_needed" }
  if (readiness ? launch?.type === "checking" : !loaded) {
    return { type: "checking" }
  }
  return { type: "ready" }
}

/** With nothing better left the backend still names a source: the one that is
 *  back first, or one nothing can start on, for the start to say why. */
function pickedInVain(
  sources: KindSources,
  usage: UsageLimitsSnapshot | null,
  now?: number
): AgentRowState | null {
  const { next } = sources
  const statusOf = (id: AgentInstanceId) => {
    const source = findSource([sources], id)
    return source && sourceStatus(source, null, usage, now)
  }
  if (next.type === "ask_user") {
    const { candidates } = next
    return candidates.length > 0 &&
      candidates.every((id) => statusOf(id)?.type === "no_address")
      ? { type: "no_address" }
      : null
  }
  if (next.type !== "picked") return null
  const status = statusOf(next.instance)
  return status?.type === "used_up" || status?.type === "no_address"
    ? status
    : null
}

/** `null`: it says nothing the row could show. */
function stateOfPick(next: PickOutcome): AgentRowState | null {
  switch (next.type) {
    case "picked":
      return { type: "ready" }
    case "ask_user":
      return { type: "none_automatic" }
    case "no_source":
      switch (next.why.type) {
        case "not_set_up":
        case "all_off":
        case "sign_in_needed":
          return { type: next.why.type }
        case "all_out":
          return next.why.earliest
            ? { type: "used_up", until: next.why.earliest }
            : { type: "used_up" }
        default:
          return null
      }
    default:
      return null
  }
}

const TONE: Record<AgentRowState["type"], AgentRowTone> = {
  installing: "busy",
  removing: "busy",
  not_installed: "muted",
  too_old: "warn",
  broken: "bad",
  off: "muted",
  not_set_up: "warn",
  all_off: "warn",
  sign_in_needed: "warn",
  used_up: "warn",
  none_automatic: "warn",
  no_address: "warn",
  ready: "good",
  checking: "busy",
}

export function rowTone(state: AgentRowState): AgentRowTone {
  return TONE[state.type]
}

/** What the row's one button does. */
export type AgentRowAction =
  | "install"
  /** It is installed by its own installer, which its site explains. */
  | "install_guide"
  | "cancel_install"
  | "update"
  | "connect"
  | "sign_in"
  | "retry"

/**
 * The one thing to do now, or `null` when there is nothing. `updatable`: a
 * newer version is ready to be installed over the one there is; `guided`:
 * Codeg doesn't install this agent itself.
 */
export function rowAction(
  state: AgentRowState,
  { updatable, guided }: { updatable: boolean; guided: boolean }
): AgentRowAction | null {
  switch (state.type) {
    case "installing":
      return state.install.cancellable ? "cancel_install" : null
    case "not_installed":
      return guided ? "install_guide" : "install"
    case "too_old":
      return "update"
    case "broken":
      // What is missing is Node.js: that is installed, not tried again.
      return state.why === "needs_runtime" ? "install" : "retry"
    case "not_set_up":
      return "connect"
    case "sign_in_needed":
      return "sign_in"
    case "ready":
    case "used_up":
    case "none_automatic":
    case "no_address":
    case "all_off":
      return updatable ? "update" : null
    default:
      return null
  }
}

/**
 * The newer version there is for it, if any. Readiness knows for the CLIs
 * Codeg keeps up to date; one it holds back, or went back from, is no offer.
 * The others are compared with the version Codeg recommends.
 */
export function newerVersion(
  agent: AcpAgentInfo,
  readiness: ReadinessSnapshot | null
): string | null {
  for (const advisory of readiness?.advisories ?? []) {
    if (advisory.type === "update_available") return advisory.version
  }
  const { distribution_type: kind, custom_source: source } = agent
  if (kind === "native" || kind === "system" || source === "manual") return null
  const { installed_version: installed, registry_version: recommended } = agent
  return hasComparableVersion(installed) &&
    hasComparableVersion(recommended) &&
    isBehindRecommended(installed, recommended)
    ? recommended
    : null
}

/** The version there is, as readiness or the last look at it found. */
export function installedVersion(
  agent: AcpAgentInfo,
  readiness: ReadinessSnapshot | null
): string | null {
  return (
    ownCliCopy(readiness)?.version ??
    readiness?.version ??
    agent.installed_version
  )
}

/** What new conversations run on now, as the row says it. */
export interface RowConnection {
  name: string
  /** What is left of its tightest limit, in percent; `null`: not known. */
  left: number | null
  /** It is paid by use. */
  metered: boolean
  /** How many more there are. */
  others: number
}

export function rowConnection(
  sources: KindSources | null,
  usage: UsageLimitsSnapshot | null,
  label: (source: SourceSummary) => string
): RowConnection | null {
  if (!sources) return null
  const { next, sources: listed } = sources
  if (next.type === "no_source" && next.why.type === "not_set_up") return null
  const source =
    (next.type === "picked" ? findSource([sources], next.instance) : null) ??
    listed.find((one) => one.enabled) ??
    listed[0]
  if (!source) return null
  const windows = accountWindows(usageReportOf(usage, source.id))
  return {
    name: label(source),
    left:
      windows.length === 0
        ? null
        : Math.min(
            ...windows.map((window) =>
              shownPercent(window.used_percent, "left")
            )
          ),
    metered: billingOf(source) === "metered",
    others: listed.filter((one) => one.id !== source.id).length,
  }
}

/** Whether the row is among those in use: on, and there. */
export function isInUse(enabled: boolean, state: AgentRowState): boolean {
  return enabled && state.type !== "not_installed"
}

/** Everything one row shows. */
export interface AgentRow {
  agent: AcpAgentInfo
  enabled: boolean
  state: AgentRowState
  readiness: ReadinessSnapshot | null
  connection: RowConnection | null
  /** How many conversations it runs now. */
  running: number
  version: string | null
  /** A newer one there is. */
  newer: string | null
  action: AgentRowAction | null
  /** It is being looked at again, or its fix is running. */
  busy: boolean
}

export interface AgentGroups<Row> {
  used: Row[]
  /** Off, or not installed: folded away and not sorted by hand. */
  unused: Row[]
}

export function groupRows<
  Row extends { enabled: boolean; state: AgentRowState },
>(rows: readonly Row[]): AgentGroups<Row> {
  const groups: AgentGroups<Row> = { used: [], unused: [] }
  for (const row of rows) {
    const group = isInUse(row.enabled, row.state) ? groups.used : groups.unused
    group.push(row)
  }
  return groups
}

export function sortAgents(agents: readonly AcpAgentInfo[]): AcpAgentInfo[] {
  return [...agents].sort(
    (a, b) => a.sort_order - b.sort_order || a.name.localeCompare(b.name)
  )
}

/** Every agent in its order after the shown ones took `order` among
 *  themselves; the rest follow. */
export function withOrder(
  agents: readonly AcpAgentInfo[],
  order: readonly AgentType[]
): AcpAgentInfo[] {
  const byType = new Map(agents.map((agent) => [agent.agent_type, agent]))
  const first = order.flatMap((type) => byType.get(type) ?? [])
  const moved = new Set(order)
  const rest = sortAgents(agents).filter(
    (agent) => !moved.has(agent.agent_type)
  )
  return [...first, ...rest].map((agent, index) => ({
    ...agent,
    sort_order: index,
  }))
}
