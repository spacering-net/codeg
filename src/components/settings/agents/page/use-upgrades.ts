"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { toast } from "sonner"

import type { InstallState, ReadinessSnapshot } from "@/lib/agent-contract"
import { getInstallErrorHintKey } from "@/lib/agent-install-error"
import { upgradeAgents } from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import { isPackage } from "./agent-row"
import type { AgentsState } from "./use-agents"

const isUpgrading = (install: InstallState | undefined): boolean =>
  install?.type === "installing" && install.upgrading === true

export interface Upgrades {
  /** `ownCopies`: the agents left out, because the user installed them. */
  upgrade: (
    upgraded: readonly AcpAgentInfo[],
    ownCopies?: readonly string[]
  ) => void
  /** Asked for, and not answered yet. */
  asking: readonly AgentType[]
}

/**
 * Upgrades the agents that are packages of Codeg's. The backend does it, one
 * after another, and goes on without this page. How each of them ended is
 * said here while the page is open, whoever asked for it: a failure at once,
 * the rest when all of them are over.
 */
export function useUpgrades({
  agents: { agents, update },
  snapshots,
  onEnded,
  onlyAsked = false,
}: {
  agents: Pick<AgentsState, "agents" | "update">
  snapshots: readonly ReadinessSnapshot[]
  /** An upgrade is over: look at the agent again. */
  onEnded: (agentType: AgentType) => void
  /** Says it only of those asked for here: where another window may say it
   *  of the others. */
  onlyAsked?: boolean
}): Upgrades {
  const t = useTranslations("AcpAgentSettings")
  const format = useFormatter()
  const [asking, setAsking] = useState<readonly AgentType[]>([])
  const before = useRef(snapshots)
  const done = useRef<AcpAgentInfo[]>([])
  const left = useRef<readonly string[]>([])
  const asked = useRef(new Set<AgentType>())

  useEffect(() => {
    const was = before.current
    before.current = snapshots
    if (was === snapshots) return
    let underWay = false
    for (const agent of agents.filter(isPackage)) {
      const { agent_type: agentType, name } = agent
      const installOf = (list: readonly ReadinessSnapshot[]) =>
        list.find(({ instance }) => instance === agentType)?.install
      const install = installOf(snapshots)
      const last = installOf(was)
      if (!install) continue
      if (install.type === "queued" || isUpgrading(install)) {
        underWay = true
        continue
      }
      // One that waited and no longer does was removed.
      if (!isUpgrading(last)) {
        if (last?.type === "queued") asked.current.delete(agentType)
        continue
      }
      const isTold = asked.current.delete(agentType) || !onlyAsked
      if (install.type !== "failed") {
        // Before the agents are read again it would offer the same upgrade.
        update(agentType, { installed_version: agent.registry_version })
        if (isTold) done.current.push(agent)
      } else if (isTold) {
        const hint = getInstallErrorHintKey(install.log)
        toast.error(
          t("toasts.agentActionFailed", { name, action: t("actions.upgrade") }),
          { description: hint ? t(hint, { name }) : install.log }
        )
      }
      onEnded(agentType)
    }
    if (underWay || done.current.length === 0) return
    const [{ name, registry_version: version }, ...others] = done.current
    const names = left.current
    done.current = []
    left.current = []
    if (others.length === 0) {
      toast.success(
        t("toasts.agentActionCompleted", {
          name,
          action: t("actions.upgrade"),
        }),
        version
          ? { description: t("toasts.localVersion", { version }) }
          : undefined
      )
      return
    }
    toast.success(
      t("toasts.upgradedAll", { count: others.length + 1 }),
      names.length > 0
        ? {
            description: t("toasts.ownCopiesLeft", {
              names: format.list(names, { type: "conjunction" }),
            }),
          }
        : undefined
    )
  }, [agents, format, onEnded, onlyAsked, snapshots, t, update])

  const upgrade = useCallback<Upgrades["upgrade"]>(
    (upgraded, ownCopies = []) => {
      left.current = ownCopies
      const types = upgraded.map((agent) => agent.agent_type)
      setAsking((prev) => [...prev, ...types])
      for (const type of types) asked.current.add(type)
      upgradeAgents(types)
        .catch((err: unknown) => {
          for (const type of types) asked.current.delete(type)
          const names = upgraded.map(({ name }) => name)
          toast.error(
            t("toasts.agentActionFailed", {
              name: format.list(names, { type: "conjunction" }),
              action: t("actions.upgrade"),
            }),
            { description: toErrorMessage(err) }
          )
        })
        .finally(() =>
          setAsking((prev) => prev.filter((type) => !types.includes(type)))
        )
    },
    [format, t]
  )
  return { upgrade, asking }
}
