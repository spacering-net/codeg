"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { create } from "zustand"

import {
  agentState,
  canUpgrade,
  isInUse,
  isPackage,
  isUpgrading,
  newerVersion,
  type ProgramState,
} from "@/components/settings/agents/page/agent-row"
import {
  useUpgrades,
  type Upgrades,
} from "@/components/settings/agents/page/use-upgrades"
import { updateAcpAgent, useAcpAgents } from "@/hooks/use-acp-agents"
import { useAgentSnapshots } from "@/hooks/use-agent-availability"
import { acpDetectAgentLocalVersion } from "@/lib/api"
import type { AcpAgentInfo, AgentType } from "@/lib/types"
import type { AgentVersions } from "@/lib/update-check-storage"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** After the app's own first check has begun (8 s): that goes first, and
 *  neither competes with the workspace's start. */
const FIRST_LOOK_DELAY_MS = 10_000

// What the window has looked at, kept here for a status bar that mounts anew.
const useLooks = create<{
  started: boolean
  /** The installs (`installKey`) that were looked at; `null`: the first look
   *  isn't over. */
  looked: readonly string[] | null
  /** What the first look found may still open the popover by itself. */
  waiting: boolean
}>(() => ({ started: false, looked: null, waiting: false }))

function installKey(agentType: AgentType, version: string | null): string {
  return `${agentType}@${version}`
}

const wasLookedAt = (
  looked: readonly string[] | null,
  { agent_type: agentType, installed_version: version }: AcpAgentInfo
): boolean => looked?.includes(installKey(agentType, version)) ?? false

let looking = false

/**
 * Looks at what is really installed: the list knows a package by the version
 * Codeg put there, and the user may have put another one in its place since.
 * One after another, as each of them asks the package manager.
 */
async function lookAt(installed: readonly AcpAgentInfo[]): Promise<void> {
  const { looked } = useLooks.getState()
  const agents = installed.filter((agent) => !wasLookedAt(looked, agent))
  if (looking || (looked && agents.length === 0)) return
  looking = true
  const found: string[] = []
  for (const agent of agents) {
    const { agent_type: agentType, installed_version: noted } = agent
    found.push(installKey(agentType, noted))
    try {
      const version = await acpDetectAgentLocalVersion(agentType)
      if (version === noted) continue
      updateAcpAgent(agentType, { installed_version: version })
      found.push(installKey(agentType, version))
    } catch (err) {
      // What the list says stands.
      console.warn("[AgentUpdates] version not read:", err)
    }
  }
  looking = false
  useLooks.setState((held) => ({
    looked: [...(held.looked ?? []), ...found],
    waiting: held.waiting || held.looked === null,
  }))
}

/** Whether what the first look found may still open the popover by itself. */
export function setWaiting(waiting: boolean): void {
  useLooks.setState({ waiting })
}

/** Drops what was looked at; a test starts from here too. */
export function resetAgentUpdates(): void {
  looking = false
  useLooks.setState({ started: false, looked: null, waiting: false })
}

registerBackendScopedStoreReset(resetAgentUpdates)

/** An agent there is a newer version of, and how far that is. */
export interface AgentUpdate {
  agent: AcpAgentInfo
  program: ProgramState | null
  /** The newer version; of one that is `done`, what it was brought to. */
  newer: string | null
  state: "offered" | "queued" | "running" | "done"
}

export interface AgentUpdates extends Upgrades {
  /** In the agents' order. */
  updates: readonly AgentUpdate[]
  waiting: boolean
  /** Leaves out the ones that are done. */
  forgetDone: () => void
}

const nothing = () => {}

/**
 * The agents that can be upgraded, by the rules of the agents' settings, those
 * being upgraded, whoever asked for it, and those that were since
 * `forgetDone`.
 */
export function useAgentUpdates(): AgentUpdates {
  const { agents, fresh } = useAcpAgents()
  const snapshots = useAgentSnapshots()
  const { started, looked, waiting } = useLooks()
  const [done, setDone] = useState<AgentVersions>({})

  useEffect(() => {
    if (started) return
    let due = false
    const start = () => {
      if (due && !document.hidden) useLooks.setState({ started: true })
    }
    const timer = setTimeout(() => {
      due = true
      start()
    }, FIRST_LOOK_DELAY_MS)
    document.addEventListener("visibilitychange", start)
    return () => {
      clearTimeout(timer)
      document.removeEventListener("visibilitychange", start)
    }
  }, [started])

  const rows = useMemo(
    () =>
      agents.map((agent) => {
        const { agent_type: agentType, enabled } = agent
        const readiness =
          snapshots.find(({ instance }) => instance === agentType) ?? null
        const { program } = agentState({
          enabled,
          readiness,
          loaded: true,
          sources: null,
          usage: null,
        })
        return {
          agent,
          enabled,
          program,
          newer: newerVersion(agent, readiness),
          queued: readiness?.install.type === "queued",
        }
      }),
    [agents, snapshots]
  )

  useEffect(() => {
    if (!started || !fresh) return
    // Every install once, and later on one before it is offered.
    const isDue = (row: (typeof rows)[number]) =>
      looked === null
        ? isPackage(row.agent) &&
          isInUse(row) &&
          row.agent.installed_version !== null
        : canUpgrade(row)
    void lookAt(rows.filter(isDue).map(({ agent }) => agent))
  }, [fresh, looked, rows, started])

  const update = useCallback(
    (agentType: AgentType, known: Partial<AcpAgentInfo>) => {
      updateAcpAgent(agentType, known)
      const { installed_version: version } = known
      if (version) setDone((held) => ({ ...held, [agentType]: version }))
    },
    []
  )
  const { upgrade, asking } = useUpgrades({
    agents: { agents, update },
    snapshots,
    onEnded: nothing,
    onlyAsked: true,
  })
  const forgetDone = useCallback(() => setDone({}), [])

  const updates = useMemo(
    () =>
      rows.flatMap((row): AgentUpdate[] => {
        const { agent, program, newer } = row
        const brought = done[agent.agent_type]
        if (isUpgrading(row)) {
          return [
            { agent, program, newer, state: row.queued ? "queued" : "running" },
          ]
        }
        if (brought && newer === null) {
          return [{ agent, program, newer: brought, state: "done" }]
        }
        return canUpgrade(row) && wasLookedAt(looked, agent)
          ? [{ agent, program, newer, state: "offered" }]
          : []
      }),
    [done, looked, rows]
  )

  return { updates, waiting, forgetDone, upgrade, asking }
}
