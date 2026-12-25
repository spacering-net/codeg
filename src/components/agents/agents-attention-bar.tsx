"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { CircleAlert, X } from "lucide-react"
import { toast } from "sonner"

import { useAgentSetup } from "@/components/agents/agent-guide"
import { Button } from "@/components/ui/button"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import type { AgentInstanceId, ReadinessSnapshot } from "@/lib/agent-contract"
import { getUpgradedAgents, openWelcomePage } from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import type { AgentType } from "@/lib/types"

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

/** Can't run until the user does something. */
function needsAttention(snapshot: ReadinessSnapshot): boolean {
  return (
    snapshot.launch.type === "blocked" &&
    snapshot.launch.reason !== "disabled" &&
    snapshot.install.type !== "installing"
  )
}

/**
 * The workspace's line after an upgrade (DESIGN §8A): an agent the user already
 * worked with isn't ready any more. "View" leads to its row on the welcome
 * page. It shows once every such agent has been checked, goes away when they
 * are ready, and once dismissed returns only for an agent it hadn't named.
 */
export function AgentsAttentionBar() {
  const t = useTranslations("AgentReadiness.attention")
  const [used, setUsed] = useState<readonly AgentType[]>([])
  const [dismissed, setDismissed] = useState(readDismissed)

  useEffect(() => {
    let cancelled = false
    getUpgradedAgents()
      .then((agents) => {
        if (!cancelled) setUsed(agents)
      })
      .catch((err: unknown) => {
        console.error("[AgentsAttentionBar] agents not read:", err)
      })
    return () => {
      cancelled = true
    }
  }, [])

  const { snapshots, listed } = useAgentSetup({ enabled: used.length > 0 })
  // Turning an agent off is the user's choice, and changes this list without
  // a new readiness snapshot.
  const { agents } = useAcpAgents()
  if (!listed) return null
  // An agent's default account goes by the agent's own name; accounts added
  // since the upgrade aren't what it broke.
  const mine = (snapshots ?? []).filter(
    (s) =>
      used.includes(s.instance) &&
      agents.some((a) => a.agent_type === s.instance && a.enabled)
  )
  if (mine.some((s) => s.launch.type === "checking")) return null
  const needing = mine.filter(needsAttention).map((s) => s.instance)
  const first = needing.find((instance) => !dismissed.includes(instance))
  if (!first) return null

  return (
    <div
      data-slot="agents-attention"
      className="flex shrink-0 items-center gap-2 border-t border-border/60 bg-muted/50 px-3 py-1 text-xs"
    >
      <CircleAlert className="size-3.5 shrink-0 text-amber-500" aria-hidden />
      <span role="status" className="min-w-0 truncate">
        {t("text")}
      </span>
      <Button
        type="button"
        variant="ghost"
        size="xs"
        onClick={() => {
          openWelcomePage({ agent: first }).catch((err) =>
            toast.error(toErrorMessage(err))
          )
        }}
      >
        {t("view")}
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="icon-xs"
        className="ms-auto"
        aria-label={t("dismiss")}
        onClick={() => {
          setDismissed(needing)
          try {
            localStorage.setItem(dismissedKey(), JSON.stringify(needing))
          } catch {
            // Storage blocked: gone for this visit only.
          }
        }}
      >
        <X aria-hidden />
      </Button>
    </div>
  )
}
