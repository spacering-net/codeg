import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import { hasSignIn } from "@/lib/source-label"
import { compareAgentType, type AgentType } from "@/lib/types"

/**
 * The featured agents, in the fixed order onboarding and the agent guide list
 * them (DESIGN §8A): the agents Codeg runs itself and can install, then
 * Gemini. It mirrors the catalog's featured order, which doesn't reach the
 * frontend yet.
 */
export const FEATURED_AGENT_KINDS: readonly AgentType[] = [
  "claude_code",
  "codex",
  "pi",
  "open_code",
  "gemini",
]

/** The one state a row shows, derived from the snapshot's fields. */
export type ReadinessStatus =
  | "ready"
  | "checking"
  | "installing"
  | "install_failed"
  | "needs_sign_in"
  | "too_old"
  | "needs_runtime"
  | "not_installed"
  | "disabled"
  | "broken"
  | "unknown"

/** Whether an install failed and left nothing to start: what was off or signed
 *  out before is there still, and an upgrade of it failed. */
export function isInstallFailed({
  install,
  launch,
}: ReadinessSnapshot): boolean {
  return (
    install.type === "failed" &&
    launch.type !== "ready" &&
    !(
      launch.type === "blocked" &&
      (launch.reason === "disabled" || launch.reason === "needs_sign_in")
    )
  )
}

/**
 * An install in progress wins (its progress is on the row), then a launchable
 * instance, then a failed install (its log and retry), then the launch state.
 */
export function readinessStatus(snapshot: ReadinessSnapshot): ReadinessStatus {
  if (snapshot.install.type === "installing") return "installing"
  const launch = snapshot.launch
  if (launch.type === "ready") return "ready"
  if (isInstallFailed(snapshot)) return "install_failed"
  if (launch.type === "checking") return "checking"
  switch (launch.reason) {
    case "disabled":
      return "disabled"
    case "not_installed":
      return "not_installed"
    case "needs_runtime":
      return "needs_runtime"
    case "too_old":
      return "too_old"
    case "needs_sign_in":
      return "needs_sign_in"
    case "broken":
      return "broken"
    default:
      return "unknown"
  }
}

/** The name of the runtime an agent needs and that isn't there. A server that
 *  doesn't say which one spoke of Node.js. */
export function missingRuntime(snapshot: ReadinessSnapshot | null): string {
  return snapshot?.missing_runtime ?? "Node.js"
}

export function isReady(snapshot: ReadinessSnapshot): boolean {
  return snapshot.launch.type === "ready"
}

/** Still moving on its own: an install running or a check not finished. */
export function isSettling(snapshot: ReadinessSnapshot): boolean {
  return (
    snapshot.install.type === "installing" ||
    snapshot.launch.type === "checking"
  )
}

/**
 * Whether Codeg found the agent on this machine: it has a binary or version,
 * something is happening to it, or it's blocked for a reason only a found
 * binary can have (too old, needs sign-in, broken).
 */
export function isDetected(snapshot: ReadinessSnapshot): boolean {
  if (snapshot.source || snapshot.version) return true
  if (snapshot.install.type !== "idle") return true
  const launch = snapshot.launch
  if (launch.type !== "blocked") return true
  return (
    launch.reason !== "not_installed" &&
    launch.reason !== "disabled" &&
    launch.reason !== "needs_runtime"
  )
}

export function instanceKind(instance: AgentInstanceId): AgentType {
  return parseAgentInstanceId(instance)?.kind ?? instance
}

/** The DOM id of an instance's row, for deep links. */
export function readinessRowId(instance: AgentInstanceId): string {
  return `readiness-row-${instance}`
}

/**
 * One snapshot per agent, what it runs on taken in: an agent with a model
 * provider needs no sign-in of its own, and one whose CLI is fine can't start
 * without anything to run on. What is wrong with the agent itself stays.
 * Connections that are all off are turned on again in the settings, and those
 * with a key get another one: no fix does it.
 */
export function agentReadiness(
  snapshots: readonly ReadinessSnapshot[],
  kinds: readonly KindSources[] | null
): ReadinessSnapshot[] {
  return snapshots
    .filter((snapshot) => instanceKind(snapshot.instance) === snapshot.instance)
    .map((snapshot) => {
      const { launch } = snapshot
      const sources = kinds?.find((one) => one.kind === snapshot.instance)
      const next = sources?.next
      const ready = launch.type === "ready"
      const startable =
        ready ||
        (launch.type === "blocked" && launch.reason === "needs_sign_in")
      if (!startable || !next || next.type === "unknown") return snapshot
      const why = next.type === "no_source" ? next.why.type : null
      const needsKey =
        why === "sign_in_needed" &&
        !sources?.sources.some((one) => one.enabled && hasSignIn(one))
      if (why === "all_off" || needsKey) {
        return {
          ...snapshot,
          launch: { type: "blocked", reason: "needs_sign_in" },
          fix: undefined,
        }
      }
      const connected = why !== "not_set_up" && why !== "sign_in_needed"
      if (connected === ready) return snapshot
      return connected
        ? { ...snapshot, launch: { type: "ready" }, fix: undefined }
        : {
            ...snapshot,
            launch: { type: "blocked", reason: "needs_sign_in" },
            fix: "sign_in",
          }
    })
}

const STATUS_RANK: Record<ReadinessStatus, number> = {
  ready: 0,
  installing: 1,
  checking: 1,
  needs_sign_in: 2,
  too_old: 3,
  needs_runtime: 3,
  install_failed: 3,
  broken: 3,
  unknown: 4,
  disabled: 5,
  not_installed: 6,
}

function compareByKind(a: ReadinessSnapshot, b: ReadinessSnapshot): number {
  return (
    compareAgentType(instanceKind(a.instance), instanceKind(b.instance)) ||
    a.instance.localeCompare(b.instance)
  )
}

/** By state, never by vendor; agents in the same state by the usual order. */
export function compareByState(
  a: ReadinessSnapshot,
  b: ReadinessSnapshot
): number {
  const rank = STATUS_RANK[readinessStatus(a)] - STATUS_RANK[readinessStatus(b)]
  return rank || compareByKind(a, b)
}

export interface ReadinessGroups {
  /** The featured kinds' default instances, in the featured order. */
  featured: ReadinessSnapshot[]
  /** Every other detected instance, by state. */
  detected: ReadinessSnapshot[]
  /** The rest, folded under "More agents". */
  more: ReadinessSnapshot[]
}

export function groupReadiness(
  snapshots: readonly ReadinessSnapshot[],
  featuredKinds: readonly AgentType[] = FEATURED_AGENT_KINDS
): ReadinessGroups {
  const featured: ReadinessSnapshot[] = []
  for (const kind of featuredKinds) {
    const snapshot = snapshots.find((s) => s.instance === kind)
    if (snapshot) featured.push(snapshot)
  }
  const featuredIds = new Set(featured.map((s) => s.instance))
  const rest = snapshots.filter((s) => !featuredIds.has(s.instance))
  return {
    featured,
    detected: rest.filter(isDetected).sort(compareByState),
    more: rest.filter((s) => !isDetected(s)).sort(compareByKind),
  }
}

/** The list with `snapshot` in place of the one for its instance. */
export function upsertSnapshot(
  list: readonly ReadinessSnapshot[],
  snapshot: ReadinessSnapshot
): ReadinessSnapshot[] {
  const index = list.findIndex((s) => s.instance === snapshot.instance)
  if (index === -1) return [...list, snapshot]
  const next = list.slice()
  next[index] = snapshot
  return next
}

/**
 * The list with every one of `changes` in it. A first list is laid under the
 * changes that arrived while it was on its way: it may have been read before
 * them, and nothing would correct it afterwards.
 */
export function upsertSnapshots(
  list: readonly ReadinessSnapshot[],
  changes: readonly ReadinessSnapshot[]
): ReadinessSnapshot[] {
  return changes.reduce<ReadinessSnapshot[]>(upsertSnapshot, [...list])
}

/** The first ready featured agent, else the first ready one by state. */
export function defaultReadyInstance(
  snapshots: readonly ReadinessSnapshot[]
): ReadinessSnapshot | null {
  const { featured, detected } = groupReadiness(snapshots)
  return featured.find(isReady) ?? detected.find(isReady) ?? null
}
