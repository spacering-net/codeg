"use client"

import { useEffect, useMemo, useRef } from "react"
import { useTranslations } from "next-intl"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

function isUsable(agent: AcpAgentInfo): boolean {
  return agent.enabled && agent.available
}

export interface AgentAvailability {
  /** Enabled and offered on this platform: worth connecting to. */
  usable: boolean
  /**
   * Usable, but its CLI/SDK isn't installed, so it can never connect. A
   * surface that skips the doomed connect shows `blockedMessage` instead.
   */
  notInstalled: boolean
  /** No agent at all is enabled: nothing to switch to either. */
  noneEnabled: boolean
  /** Why the agent cannot be used, known from the registry alone — before,
   *  and whatever becomes of, any connect. `null` when nothing is wrong. */
  blockedMessage: string | null
}

/** What the agent registry says about the agent a composer is set to. */
export function useAgentAvailability(agentType: AgentType): AgentAvailability {
  const t = useTranslations("Folder.chat.welcomeInputPanel")
  const tSelector = useTranslations("Folder.chat.agentSelector")
  const { agents, fresh } = useAcpAgents()
  return useMemo(() => {
    const info = agents.find((agent) => agent.agent_type === agentType)
    const usable = info != null && isUsable(info)
    const notInstalled = usable && !info.installed_version
    const noneEnabled = fresh && !agents.some((agent) => agent.enabled)
    let blockedMessage: string | null = null
    if (notInstalled) {
      // Claude Code / Codex install a separate ACP adapter package rather than
      // the vendor CLI, so the generic "not installed" reads as wrong to
      // anyone who has `claude`/`codex` in their terminal. Name the adapter.
      blockedMessage = t(
        info.is_acp_adapter ? "agentAdapterNotInstalled" : "agentNotInstalled",
        { agent: getAgentLabel(agentType) }
      )
    } else if (noneEnabled) {
      blockedMessage = tSelector("noEnabledAgents")
    }
    return { usable, notInstalled, noneEnabled, blockedMessage }
  }, [agents, fresh, agentType, t, tSelector])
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
