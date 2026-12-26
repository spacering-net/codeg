"use client"

import { useCallback, useRef } from "react"
import { useTranslations } from "next-intl"
import { AgentIcon } from "@/components/agent-icon"
import type { ComposerSourceMenu } from "@/components/chat/source-menu"
import { ScrollArea } from "@/components/ui/scroll-area"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

/** A composer's agent, and switching it: what the agent settings popover
 *  shows down its left side and, when the agent cannot run, on its right. */
export interface ComposerAgentPicker {
  /** The user picked an agent — the one already shown included, which is
   *  still a pick. */
  onSelect: (agentType: AgentType) => void
  /** The conversation keeps the agent it was started with: the list only
   *  shows which one. */
  locked: boolean
  /** Why the agent shown cannot be used: not installed, failed to connect. */
  error: string | null
  /** No agent is enabled: no list to show, and a draft has no agent. */
  noneEnabled: boolean
  onOpenAgentsSettings?: () => void
  /** Offered beside the error when there is something to diagnose. */
  onDiagnose?: () => void
  /** Which of the agent's sources it runs on: the chip in the row below the
   *  box, there once the agent has two. */
  source?: ComposerSourceMenu
  /** That one can't start as it is: signed out, not installed. */
  sourceBlocked?: boolean
  /** The agent is signed out, so it lists no models: opens its sign-in. */
  signInForModels?: () => void
}

/**
 * The enabled agents, top to bottom in the user's order (Settings → Agents),
 * as a strip of icons down the side of the agent settings popover. Its height
 * is the popover's, never the other way round: it is laid over the column kept
 * for it and scrolls on its own.
 */
export function SettingsAgentRail({
  agentType,
  locked,
  onSelect,
}: {
  agentType: AgentType | null
  locked: boolean
  onSelect: (agentType: AgentType) => void
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const tSelector = useTranslations("Folder.chat.agentSelector")
  const { agents: allAgents } = useAcpAgents()
  const agents = allAgents.filter((agent) => agent.enabled)
  const roving = useRovingFocus(
    agents.filter((agent) => agent.available).map((agent) => agent.agent_type),
    agentType
  )
  const selectedRef = useRef<HTMLButtonElement | null>(null)
  // Opens on the agent in use, however far down the list it is. Set on the
  // viewport rather than through `scrollIntoView`, which would also scroll
  // whatever is around the popover.
  const handleViewport = useCallback((viewport: HTMLElement | null) => {
    const selected = selectedRef.current
    if (!viewport || !selected) return
    viewport.scrollTop = Math.max(
      0,
      selected.offsetTop - (viewport.clientHeight - selected.offsetHeight) / 2
    )
  }, [])

  return (
    <div className="relative w-12 shrink-0 border-e">
      <div className="absolute inset-0 flex flex-col">
        <ScrollArea className="min-h-0 flex-1" onViewportRef={handleViewport}>
          <div
            role="group"
            aria-label={t("agentList")}
            {...roving.groupProps}
            className="relative flex flex-col items-center gap-0.5 p-1.5"
          >
            {agents.map((agent) => {
              const selected = agent.agent_type === agentType
              const notInstalled = agent.available && !agent.installed_version
              const label = getAgentLabel(agent.agent_type)
              const hint = notInstalled
                ? tSelector("notInstalled")
                : locked && !selected
                  ? t("agentLocked")
                  : null
              const disabled = locked || !agent.available
              return (
                <button
                  key={agent.agent_type}
                  ref={selected ? selectedRef : undefined}
                  type="button"
                  data-slot="settings-agent"
                  data-agent-type={agent.agent_type}
                  aria-label={label}
                  aria-pressed={selected}
                  title={hint ? `${label} · ${hint}` : label}
                  disabled={disabled}
                  {...(disabled ? {} : roving.itemProps(agent.agent_type))}
                  onClick={() => onSelect(agent.agent_type)}
                  className={cn(
                    "relative flex size-8 shrink-0 items-center justify-center rounded-lg transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50",
                    selected ? "bg-primary/10" : !disabled && "hover:bg-muted",
                    disabled && "cursor-not-allowed",
                    disabled && !selected && "opacity-40"
                  )}
                >
                  <AgentIcon agentType={agent.agent_type} className="size-4" />
                  {notInstalled ? (
                    <span
                      aria-hidden
                      className="absolute end-1 top-1 size-1.5 rounded-full bg-amber-500 ring-1 ring-popover"
                    />
                  ) : null}
                </button>
              )
            })}
          </div>
        </ScrollArea>
      </div>
    </div>
  )
}
