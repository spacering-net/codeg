// What a row of the agents list says and offers, from the agent's readiness
// and its sources: about its program, and about what it runs on. Pure, so the
// order of the states is written down once.

import {
  isInstallFailed,
  missingRuntime,
  type Installing,
} from "@/components/agents/readiness-row"
import type {
  AgentInstanceId,
  BlockReason,
  KindSources,
  ReadinessSnapshot,
  SourceSummary,
} from "@/lib/agent-contract"
import {
  accountWindows,
  findSource,
  keyIsOurs,
  shutOutBy,
  sourceStatus,
  usageReportOf,
} from "@/lib/source-label"
import type { AcpAgentInfo, AgentType, UsageLimitsSnapshot } from "@/lib/types"
import { shownPercent } from "@/lib/usage-limits/format"

import { billingOf, firstShutOut } from "../sources/source-view"
import { isInstallUnused, ownCliCopy, type RunningActionKind } from "./checks"
import { hasComparableVersion, isBehindRecommended } from "./versions"

/** What is wrong with an agent's program, or being done to it. */
export type ProgramState =
  | { type: "installing"; install: Installing }
  | { type: "removing" }
  | { type: "not_installed" }
  | { type: "too_old" }
  /** It is there and can't be started. */
  | { type: "broken"; why: "install_failed" | "broken" }
  /** `runtime`: the name of the one that is missing. */
  | { type: "broken"; why: "needs_runtime"; runtime: string }
  | { type: "checking" }

/** Why a new conversation has nothing to run on without the user. */
export type ConnectionProblem =
  | { type: "not_set_up" }
  | { type: "all_off" }
  | { type: "sign_in_needed" }
  /** `isOurs`: another one can be entered in Codeg. */
  | { type: "key_refused" | "no_key"; isOurs: boolean }
  | { type: "used_up"; until?: string }
  /** There are sources to use, and none may be used without the user. */
  | { type: "none_automatic" }
  /** The provider it would run on has no address for the agent. */
  | { type: "no_address" }

/** What there is to say of an agent, each about its own column; `null`:
 *  nothing, all is well there. */
export interface AgentState {
  program: ProgramState | null
  /** `program` without what is being done to it now. */
  settled: ProgramState | null
  problem: ConnectionProblem | null
}

export interface AgentStateInput {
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
}

export function agentState(input: AgentStateInput): AgentState {
  const launch = input.readiness?.launch
  const reason = launch?.type === "blocked" ? launch.reason : null
  const settled = settledState(input, reason)
  return {
    program: underWay(input) ?? settled,
    settled,
    // One that isn't there is installed first, and one that is off is off.
    problem:
      input.enabled && reason !== "not_installed"
        ? connectionProblem(input, reason)
        : null,
  }
}

/** What is being done to it, by this page or by the backend. */
function underWay({
  readiness,
  changing,
}: AgentStateInput): ProgramState | null {
  if (readiness?.install.type === "installing") {
    return { type: "installing", install: readiness.install }
  }
  if (changing === "uninstall_binary" || changing === "uninstall_npx") {
    return { type: "removing" }
  }
  return changing
    ? { type: "installing", install: { type: "installing" } }
    : null
}

/** The most urgent one. */
function settledState(
  { readiness, loaded }: AgentStateInput,
  reason: BlockReason | null
): ProgramState | null {
  if (readiness && isInstallFailed(readiness)) {
    return { type: "broken", why: "install_failed" }
  }
  if (reason === "not_installed" || reason === "too_old") {
    return { type: reason }
  }
  if (reason === "needs_runtime") {
    return { type: "broken", why: reason, runtime: missingRuntime(readiness) }
  }
  if (reason === "broken" || reason === "unknown") {
    return { type: "broken", why: "broken" }
  }
  const checking = readiness ? readiness.launch.type === "checking" : !loaded
  return checking ? { type: "checking" } : null
}

function connectionProblem(
  { sources, usage, now }: AgentStateInput,
  reason: BlockReason | null
): ConnectionProblem | null {
  if (sources) {
    const { next } = sources
    const vain = pickedInVain(sources, usage, now)
    if (vain) return vain
    if (next.type === "picked") return null
    if (next.type === "ask_user") return { type: "none_automatic" }
    const why = next.type === "no_source" ? next.why : null
    switch (why?.type) {
      case "not_set_up":
      case "all_off":
        return { type: why.type }
      case "sign_in_needed":
        return shutOutProblem(sources)
      case "all_out":
        return why.earliest
          ? { type: "used_up", until: why.earliest }
          : { type: "used_up" }
    }
  }
  // Without a word from its connections: what the agent's own settings say.
  return reason === "needs_sign_in" ? { type: "sign_in_needed" } : null
}

/** Every one that is on is shut out: what lets one in again. */
function shutOutProblem(sources: KindSources): ConnectionProblem {
  const source = firstShutOut(sources)
  if (source) {
    const type = shutOutBy(source)
    if (type !== "signed_out") return { type, isOurs: keyIsOurs(source) }
  }
  return { type: "sign_in_needed" }
}

/** With nothing better left the backend still names a source: the one that is
 *  back first, or one nothing can start on, for the start to say why. */
function pickedInVain(
  sources: KindSources,
  usage: UsageLimitsSnapshot | null,
  now?: number
): ConnectionProblem | null {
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

/** What can be done about an agent from its row. */
export type AgentRowAction =
  | "install"
  /** It is installed by its own installer, which its site explains. */
  | "install_guide"
  | "cancel_install"
  | "update"
  | "connect"
  | "sign_in"
  | "change_key"
  | "retry"

/** The one thing to do about its program now, or `null`. */
export function programAction({
  agent,
  program,
  newer,
}: Pick<AgentRow, "agent" | "program" | "newer">): AgentRowAction | null {
  switch (program?.type) {
    case "installing":
      return program.install.cancellable ? "cancel_install" : null
    case "removing":
      return null
    case "not_installed":
      // Codeg doesn't install a program of the system's itself.
      return agent.distribution_type === "system" ? "install_guide" : "install"
    case "too_old":
      return "update"
    case "broken":
      // What is missing is Node.js: that is installed, not tried again.
      return program.why === "needs_runtime" ? "install" : "retry"
    default:
      return newer ? "update" : null
  }
}

/** The one thing to do about what it runs on, or `null`: the rest is put
 *  right among its connections. */
export function connectionAction(
  problem: ConnectionProblem | null
): AgentRowAction | null {
  switch (problem?.type) {
    case "not_set_up":
      return "connect"
    case "sign_in_needed":
      return "sign_in"
    case "key_refused":
    case "no_key":
      return problem.isOurs ? "change_key" : null
    default:
      return null
  }
}

/**
 * The newer version there is for it, if any. Readiness knows for the CLIs
 * Codeg keeps up to date; one it holds back, or went back from, is no offer.
 * The others are compared with the version Codeg recommends, unless an upgrade
 * would change nothing.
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
  if (isInstallUnused(readiness)) return null
  const { installed_version: installed, registry_version: recommended } = agent
  if (!hasComparableVersion(recommended)) return null
  const isBehind = (version: string | null | undefined) =>
    hasComparableVersion(version) && isBehindRecommended(version, recommended)
  // Either may be from before an upgrade that the other knows of already.
  const started = readiness?.version
  const isUpgraded = hasComparableVersion(started) && !isBehind(started)
  return isBehind(installed) && !isUpgraded ? recommended : null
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

/** Whether it is being installed for the first time. That turns it on once it
 *  is over, so until then it isn't turned on or off by hand. */
export function isFirstInstall({
  program,
  settled,
  version,
}: Pick<AgentRow, "program" | "settled" | "version">): boolean {
  return (
    program?.type === "installing" &&
    (settled?.type === "not_installed" || version === null)
  )
}

/** Whether the row is among those in use: on, and there. */
export function isInUse({
  enabled,
  program,
}: Pick<AgentRow, "enabled" | "program">): boolean {
  return enabled && program?.type !== "not_installed"
}

/** Whether it is a package Codeg installs, and brings to another version when
 *  asked. The native CLIs have copies of their own: Codeg's, which it upgrades
 *  by itself, and the user's, updated by what they were installed with. */
export function isPackage({
  distribution_type: type,
}: Pick<AcpAgentInfo, "distribution_type">): boolean {
  return type === "npx" || type === "uvx" || type === "binary"
}

/** Whether a package of Codeg's is being changed, or is about to be. */
export function isChanging(
  agent: AcpAgentInfo,
  snapshots: readonly ReadinessSnapshot[]
): boolean {
  const type = snapshots.find(({ instance }) => instance === agent.agent_type)
    ?.install.type
  return isPackage(agent) && (type === "queued" || type === "installing")
}

/** Whether Codeg can bring it to the newer version there is. */
export function canUpgrade(
  row: Pick<AgentRow, "agent" | "enabled" | "program" | "newer" | "queued">
): boolean {
  return hasNewer(row) && !row.queued && isPackage(row.agent)
}

/** Whether another version of it is on its way. */
export function isUpgrading({
  agent,
  program,
  queued,
}: Pick<AgentRow, "agent" | "program" | "queued">): boolean {
  return (
    isPackage(agent) &&
    (queued ||
      (program?.type === "installing" && program.install.upgrading === true))
  )
}

/** Whether it is one in use that there is a newer version of, and that nothing
 *  is done to now. */
export function hasNewer({
  enabled,
  program,
  newer,
}: Pick<AgentRow, "enabled" | "program" | "newer">): boolean {
  return (
    isInUse({ enabled, program }) &&
    newer !== null &&
    program?.type !== "installing" &&
    program?.type !== "removing"
  )
}

/** Everything one row shows. */
export interface AgentRow extends AgentState {
  agent: AcpAgentInfo
  enabled: boolean
  readiness: ReadinessSnapshot | null
  connection: RowConnection | null
  version: string | null
  /** A newer one there is. */
  newer: string | null
  /** It is being looked at again, or its fix is running. */
  busy: boolean
  /** It is upgraded once the agents before it are. */
  queued: boolean
}

export interface AgentGroups<Row> {
  used: Row[]
  /** Off, or not installed: folded away and not sorted by hand. */
  unused: Row[]
}

export function groupRows<Row extends Pick<AgentRow, "enabled" | "program">>(
  rows: readonly Row[]
): AgentGroups<Row> {
  const groups: AgentGroups<Row> = { used: [], unused: [] }
  for (const row of rows) (isInUse(row) ? groups.used : groups.unused).push(row)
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
