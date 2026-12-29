"use client"

import { useEffect, useMemo, useRef } from "react"
import { useTranslations } from "next-intl"
import { create } from "zustand"
import { useShallow } from "zustand/react/shallow"
import {
  instanceKind,
  isDetected,
  upsertSnapshot,
  upsertSnapshots,
} from "@/components/agents/readiness-row/readiness-status"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import {
  parseReadinessSnapshot,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
} from "@/lib/api/agent-readiness"
import { getAgentLabel } from "@/lib/custom-agents"
import { onTransportReconnect } from "@/lib/platform"
import type { AcpAgentInfo, AgentType } from "@/lib/types"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

// What the backend found of every agent, read once and shared by the window.
// The list stays once the last reader unmounts, and the next one to mount
// reads it again, showing the held one meanwhile.
const useReadinessStore = create<{
  snapshots: readonly ReadinessSnapshot[]
  /** The missing agents being looked for again: missing until every source has
   *  its answer. Which source a message goes out on depends on all of them. */
  lookedFor: readonly AgentType[]
}>(() => ({ snapshots: [], lookedFor: [] }))

let latestRead = 0
/** What changed since the latest read was sent: laid over its answer, which
 *  may be from before that. */
let changedSince: ReadinessSnapshot[] = []

/** `snapshot` as it is held. Of an agent being looked at again, what was found
 *  before stands until then; what is being done to it doesn't. `null`: nothing
 *  was found of it yet. */
function heldAs(snapshot: ReadinessSnapshot): ReadinessSnapshot | null {
  if (snapshot.launch.type !== "checking") return snapshot
  const before = useReadinessStore
    .getState()
    .snapshots.find((one) => one.instance === snapshot.instance)
  return before ? { ...before, install: snapshot.install } : null
}

function readSnapshots(): void {
  latestRead += 1
  const read = latestRead
  changedSince = []
  Promise.resolve()
    .then(() => listAgentReadiness())
    .then((list) => {
      if (read !== latestRead) return
      const snapshots = list.flatMap((value) => {
        const snapshot = parseReadinessSnapshot(value)
        return snapshot ? [heldAs(snapshot) ?? snapshot] : []
      })
      useReadinessStore.setState({
        snapshots: upsertSnapshots(snapshots, changedSince),
      })
    })
    .catch(() => {
      // What was found before stands. Nothing found out yet keeps no agent
      // from connecting either: the backend looks for itself.
    })
}

function applyChange(value: ReadinessSnapshot): void {
  const told = parseReadinessSnapshot(value)
  const snapshot = told && heldAs(told)
  if (!snapshot) return
  changedSince = upsertSnapshot(changedSince, snapshot)
  useReadinessStore.setState(({ snapshots }) => ({
    snapshots: upsertSnapshot(snapshots, snapshot),
  }))
}

let readers = 0
let disposers: Array<() => void> = []

function followSnapshots(): () => void {
  readers += 1
  if (readers === 1) {
    readSnapshots()
    try {
      disposers.push(subscribeAgentReadiness(applyChange, readSnapshots))
      const offReconnect = onTransportReconnect(readSnapshots)
      if (offReconnect) disposers.push(offReconnect)
    } catch {
      // No transport to subscribe through: every first reader still reads.
    }
  }
  return () => {
    // Never below zero: a test's reset may have counted this one out.
    readers = Math.max(0, readers - 1)
    if (readers === 0) stopFollowing()
  }
}

function stopFollowing(): void {
  const running = disposers
  disposers = []
  for (const dispose of running) dispose()
}

function forgetSnapshots(): void {
  // An answer still on its way is the old backend's.
  latestRead += 1
  changedSince = []
  lookedAgainAt.clear()
  useReadinessStore.setState({ snapshots: [], lookedFor: [] })
}

registerBackendScopedStoreReset(forgetSnapshots)

/** Test-only: drops what is held and every subscription. */
export function resetAgentAvailability(): void {
  readers = 0
  stopFollowing()
  forgetSnapshots()
}

function isMissing({ launch }: ReadinessSnapshot): boolean {
  return launch.type === "blocked" && launch.reason === "not_installed"
}

/** What the user can put right in a terminal, out of Codeg's sight: getting
 *  the agent, a newer one, or the Node.js it needs. */
function isGotElsewhere({ launch }: ReadinessSnapshot): boolean {
  return (
    launch.type === "blocked" &&
    (launch.reason === "not_installed" ||
      launch.reason === "too_old" ||
      launch.reason === "needs_runtime")
  )
}

/**
 * The agents nothing was found of, whichever of their sources they run on. One
 * that was found is never among them, though it is too old or something else is
 * wrong with it: connecting says what.
 */
function kindsNotInstalled(
  snapshots: readonly ReadinessSnapshot[],
  lookedFor: readonly AgentType[]
): AgentType[] {
  const missing = new Set<AgentType>(lookedFor)
  const found = new Set<AgentType>()
  for (const snapshot of snapshots) {
    const kind = instanceKind(snapshot.instance)
    // Asked first: an install under way, or one that failed, counts as
    // detected.
    if (isMissing(snapshot)) missing.add(kind)
    else if (isDetected(snapshot) && !lookedFor.includes(kind)) found.add(kind)
  }
  return [...missing].filter((kind) => !found.has(kind))
}

/** However often the window is focused, one is looked for this seldom. */
const LOOK_AGAIN_MS = 5000
const lookedAgainAt = new Map<AgentType, number>()

/**
 * Has the backend look for an agent again, on every source that lacks it or
 * what it needs. By itself it looks for each once, and the user may have
 * installed or updated this one in a terminal since.
 */
async function lookAgainFor(agentType: AgentType): Promise<void> {
  const { snapshots, lookedFor } = useReadinessStore.getState()
  const instances = snapshots
    .filter(
      (one) => instanceKind(one.instance) === agentType && isGotElsewhere(one)
    )
    .map((one) => one.instance)
  if (instances.length === 0 || lookedFor.includes(agentType)) return
  const now = Date.now()
  if (now - (lookedAgainAt.get(agentType) ?? 0) < LOOK_AGAIN_MS) return
  lookedAgainAt.set(agentType, now)
  if (kindsNotInstalled(snapshots, lookedFor).includes(agentType))
    useReadinessStore.setState({ lookedFor: [...lookedFor, agentType] })
  const answers = await Promise.allSettled(
    instances.map((instance) => refreshAgentReadiness(instance))
  )
  // Of a refused one, what was found before stands; the next focus asks again.
  // The changes tell the same, but may come after these answers.
  for (const answer of answers)
    if (answer.status === "fulfilled") answer.value.forEach(applyChange)
  useReadinessStore.setState((state) => ({
    lookedFor: state.lookedFor.filter((kind) => kind !== agentType),
  }))
}

/** The agents that aren't installed, as far as is known: the one answer for
 *  every surface that marks them or keeps a draft from connecting to one. */
export function useNotInstalledAgents(): readonly AgentType[] {
  useEffect(followSnapshots, [])
  return useReadinessStore(
    useShallow((state) => kindsNotInstalled(state.snapshots, state.lookedFor))
  )
}

/** What the backend found of every agent, and what it is doing to it. */
export function useAgentSnapshots(): readonly ReadinessSnapshot[] {
  useEffect(followSnapshots, [])
  return useReadinessStore((state) => state.snapshots)
}

function isUsable(agent: AcpAgentInfo): boolean {
  return agent.enabled && agent.available
}

export interface AgentAvailability {
  /** Enabled and offered on this platform: worth connecting to. */
  usable: boolean
  /**
   * Usable, but nothing of it was found on the backend's machine, so it can't
   * connect. A surface that skips the doomed connect shows `blockedMessage`
   * instead. False until that is known.
   */
  notInstalled: boolean
  /** No agent at all is enabled: nothing to switch to either. */
  noneEnabled: boolean
  /** Why the agent cannot be used, known before, and whatever becomes of, any
   *  connect. `null` when nothing is wrong. */
  blockedMessage: string | null
}

/** Whether the agent a composer is set to can be used here at all. */
export function useAgentAvailability(agentType: AgentType): AgentAvailability {
  const t = useTranslations("Folder.chat.welcomeInputPanel")
  const tSelector = useTranslations("Folder.chat.agentSelector")
  const { agents, fresh } = useAcpAgents()
  const missing = useNotInstalledAgents()
  const availability = useMemo(() => {
    const info = agents.find((agent) => agent.agent_type === agentType)
    const usable = info != null && isUsable(info)
    const notInstalled = usable && missing.includes(agentType)
    const noneEnabled = fresh && !agents.some((agent) => agent.enabled)
    let blockedMessage: string | null = null
    if (notInstalled) {
      blockedMessage = t("agentNotInstalled", {
        agent: getAgentLabel(agentType),
      })
    } else if (noneEnabled) {
      blockedMessage = tSelector("noEnabledAgents")
    }
    return { usable, notInstalled, noneEnabled, blockedMessage }
  }, [agents, fresh, missing, agentType, t, tSelector])
  const { usable } = availability
  const gotElsewhere = useReadinessStore((state) =>
    state.snapshots.some(
      (one) => instanceKind(one.instance) === agentType && isGotElsewhere(one)
    )
  )
  useEffect(() => {
    if (!usable || !gotElsewhere) return
    const lookAgain = () => void lookAgainFor(agentType)
    window.addEventListener("focus", lookAgain)
    return () => window.removeEventListener("focus", lookAgain)
  }, [usable, gotElsewhere, agentType])
  return availability
}

/**
 * Moves a draft off an agent that is disabled or not offered here, onto the
 * first usable one in the user's order. `onFallback` is a system pick, kept
 * apart from the user's so the host does not take it for a confirmed choice.
 *
 * Lives in the host rather than in the agent list: the list is in the agent
 * settings popover, mounted only while that is open.
 */
export function useAgentFallback(
  agentType: AgentType,
  onFallback: ((agentType: AgentType) => void) | undefined,
  enabled: boolean
): void {
  const { agents } = useAcpAgents()
  const onFallbackRef = useRef(onFallback)
  useEffect(() => {
    onFallbackRef.current = onFallback
  }, [onFallback])
  useEffect(() => {
    if (!enabled) return
    const usable = agents.filter(isUsable)
    if (usable.some((agent) => agent.agent_type === agentType)) return
    const first = usable[0]
    if (first) onFallbackRef.current?.(first.agent_type)
  }, [agents, agentType, enabled])
}
