"use client"

import { useEffect, useState } from "react"
import { toast } from "sonner"

import { useAgentSetup } from "@/components/agents/agent-guide"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import type {
  AgentInstanceId,
  KindSources,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { getUpgradedAgents, openWelcomePage } from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import type { AgentType } from "@/lib/types"
import { useSources } from "@/stores/sources-store"

/** Per backend: a remote workspace's window shares this one's storage. */
function dismissedKey(): string {
  return `codeg:agents-attention-dismissed:${getActiveRemoteConnectionId() ?? "local"}`
}

function readDismissed(): AgentInstanceId[] {
  if (typeof window === "undefined") return []
  try {
    const value: unknown = JSON.parse(
      localStorage.getItem(dismissedKey()) ?? "[]"
    )
    return Array.isArray(value)
      ? value.filter((id): id is AgentInstanceId => typeof id === "string")
      : []
  } catch {
    return []
  }
}

const isSignedOut = ({ launch }: ReadinessSnapshot): boolean =>
  launch.type === "blocked" && launch.reason === "needs_sign_in"

/** Can't run until the user does something. That it is signed out in the
 *  terminal is nothing to them while it runs on another connection. */
function needsAttention(
  snapshot: ReadinessSnapshot,
  kinds: readonly KindSources[] | null
): boolean {
  const { launch, install, instance } = snapshot
  if (
    launch.type !== "blocked" ||
    launch.reason === "disabled" ||
    install.type === "installing"
  ) {
    return false
  }
  const next = kinds?.find(({ kind }) => kind === instance)?.next
  if (!isSignedOut(snapshot) || !next || next.type === "unknown") return true
  return (
    next.type === "no_source" &&
    (next.why.type === "not_set_up" || next.why.type === "sign_in_needed")
  )
}

export interface AgentsAttention {
  /** The agents it is about; at least one. */
  agents: AgentInstanceId[]
  /** Opens the welcome page at the first of them. */
  view: () => void
  dismiss: () => void
}

/**
 * The notice after an upgrade (DESIGN §8A), an entry of the status bar's
 * alerts: agents the user already worked with aren't ready any more. It is
 * there once every such agent has been checked, goes away when they are ready,
 * and once dismissed returns only for an agent it hadn't named.
 */
export function useAgentsAttention(): AgentsAttention | null {
  const [used, setUsed] = useState<readonly AgentType[]>([])
  const [dismissed, setDismissed] = useState(readDismissed)

  useEffect(() => {
    let cancelled = false
    getUpgradedAgents()
      .then((agents) => {
        if (!cancelled) setUsed(agents)
      })
      .catch((err: unknown) => {
        console.error("[useAgentsAttention] agents not read:", err)
      })
    return () => {
      cancelled = true
    }
  }, [])

  const { snapshots, listed } = useAgentSetup({ enabled: used.length > 0 })
  // Turning an agent off is the user's choice, and changes this list without
  // a new readiness snapshot.
  const { agents: all } = useAcpAgents()
  const { kinds, error } = useSources()
  if (!listed) return null
  // An agent's own settings go by the agent's id; the connections added since
  // the upgrade aren't what it broke.
  const mine = (snapshots ?? []).filter(
    (s) =>
      used.includes(s.instance) &&
      all.some((a) => a.agent_type === s.instance && a.enabled)
  )
  if (mine.some((s) => s.launch.type === "checking")) return null
  // What the agents run on is still being read.
  if (!kinds && !error && mine.some(isSignedOut)) return null
  const needing = mine
    .filter((s) => needsAttention(s, kinds))
    .map((s) => s.instance)
  const agents = needing.filter((instance) => !dismissed.includes(instance))
  if (agents.length === 0) return null

  return {
    agents,
    view: () => {
      openWelcomePage({ agent: agents[0] }).catch((err) =>
        toast.error(toErrorMessage(err))
      )
    },
    dismiss: () => {
      setDismissed(needing)
      try {
        localStorage.setItem(dismissedKey(), JSON.stringify(needing))
      } catch {
        // Storage blocked: gone for this visit only.
      }
    },
  }
}
