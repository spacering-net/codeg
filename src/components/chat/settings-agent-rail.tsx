"use client"

import { useCallback, useRef, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { AgentIcon } from "@/components/agent-icon"
import type { RequestAnswerer } from "@/components/chat/connection-blocking-prompts"
import type { ComposerSourceMenu } from "@/components/chat/source-menu"
import type { TrustRequest } from "@/components/chat/trust-card"
import { ScrollArea } from "@/components/ui/scroll-area"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { useNotInstalledAgents } from "@/hooks/use-agent-availability"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import type { Carried } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

/** A mode the user has to pick, or agree to go without. */
export interface AsksMode {
  /** The one the agent began in, which nobody had agreed to. */
  startedIn: string | null
  /** They agreed. */
  agreed: boolean
  onAgree: () => void
}

/** It couldn't be read whether there is one to pick. */
export interface ModeUnread {
  retrying: boolean
  onRetry: () => void
}

/** Going on with another agent in an open conversation, as its agent settings
 *  show it. */
export interface AgentSwitchView {
  /** The agent the conversation is with. */
  inUse: AgentType
  /** Others that can't be used as they are. */
  notReady: readonly AgentType[]
  /** One of those, clicked: in place of the composer's agent until the panel
   *  closes. */
  shown: {
    agent: AgentType
    /** What it lacks, and the ways to it. */
    missing: ReactNode
    /** Goes on with it; `null` while it can't. */
    onSwitch: (() => void) | null
  } | null
  /** The composer's agent is picked for the next message. */
  pending: {
    /** How much of the conversation goes along; `null`: not known, or nothing
     *  to say. */
    carried: Carried | null
    mode: AsksMode | null
    unread?: ModeUnread
  } | null
  /** Opens or closes the panel, once for every new one. */
  panel: { open: boolean } | null
  onOpenChange: (open: boolean) => void
}

/** A composer's agent, and switching it: what the agent settings popover
 *  shows down its left side and, when the agent cannot run, on its right. */
export interface ComposerAgentPicker {
  /** The user picked an agent — the one already shown included, which is
   *  still a pick. */
  onSelect: (agentType: AgentType) => void
  /** The conversation keeps its agent: the list only shows which one. */
  locked: boolean
  /** A sub-agent's: which agent it runs on was its parent's to say. */
  followsParent?: boolean
  /** Of an open conversation. */
  next?: AgentSwitchView
  /** A turn runs: an agent picked now takes over after it. */
  turnRuns?: boolean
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
  /** What the agent asks before it opens the folder, and so before it has any
   *  settings: asked in their place. */
  trust?: { request: TrustRequest; onRespond: RequestAnswerer } | null
  /** The agent is signed out, so it lists no models: opens its sign-in. */
  signInForModels?: () => void
}

/** Why the others can't be picked, while the list is locked. */
export function useLockedHint({
  locked,
  followsParent,
}: Pick<ComposerAgentPicker, "locked" | "followsParent">): string | null {
  const t = useTranslations("Folder.chat.messageInput")
  if (!locked) return null
  return t(followsParent ? "agentLockedSubAgent" : "agentLocked")
}

/**
 * The enabled agents, top to bottom in the user's order (Settings → Agents),
 * as a strip of icons down the side of the agent settings popover. Its height
 * is the popover's, never the other way round: it is laid over the column kept
 * for it and scrolls on its own. On the phone, the same down the side of the
 * sheet, in icons a finger wide.
 */
export function SettingsAgentRail({
  agentType,
  picker,
  onSelect,
}: {
  /** The one the panel shows. */
  agentType: AgentType | null
  picker: Pick<ComposerAgentPicker, "locked" | "followsParent" | "next">
  onSelect: (agentType: AgentType) => void
}) {
  const t = useTranslations("Folder.chat.messageInput")
  const tSelector = useTranslations("Folder.chat.agentSelector")
  const tMenu = useTranslations("SourceMenu")
  const { locked, next } = picker
  const lockedHint = useLockedHint(picker)
  const phone = useMobileUi()
  const { agents: allAgents } = useAcpAgents()
  const notInstalledAgents = useNotInstalledAgents()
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
    <div className={cn("relative shrink-0 border-e", phone ? "w-16" : "w-12")}>
      <div className="absolute inset-0 flex flex-col">
        <ScrollArea className="min-h-0 flex-1" onViewportRef={handleViewport}>
          <div
            role="group"
            aria-label={t("agentList")}
            {...roving.groupProps}
            className={cn(
              "relative flex flex-col items-center p-1.5",
              phone ? "gap-1" : "gap-0.5"
            )}
          >
            {agents.map((agent) => {
              const selected = agent.agent_type === agentType
              const notInstalled =
                agent.available && notInstalledAgents.includes(agent.agent_type)
              const inUse = agent.agent_type === next?.inUse
              const notReady =
                notInstalled ||
                (agent.available &&
                  !locked &&
                  next?.notReady.includes(agent.agent_type))
              const label = getAgentLabel(agent.agent_type)
              const hintOf = () => {
                if (notInstalled) return tSelector("notInstalled")
                if (selected) return null
                if (locked) return lockedHint
                if (!next || !agent.available) return null
                if (inUse) return tMenu("keepAgent")
                return tMenu(notReady ? "out.other" : "fromNext")
              }
              const hint = hintOf()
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
                  aria-current={inUse || undefined}
                  title={hint ? `${label} · ${hint}` : label}
                  disabled={disabled}
                  {...(disabled ? {} : roving.itemProps(agent.agent_type))}
                  onClick={() => onSelect(agent.agent_type)}
                  className={cn(
                    "relative flex shrink-0 items-center justify-center transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50",
                    phone ? "size-11 rounded-xl" : "size-8 rounded-lg",
                    selected ? "bg-primary/10" : !disabled && "hover:bg-muted",
                    inUse && !selected && "border border-foreground/20",
                    disabled && "cursor-not-allowed",
                    disabled && !selected && "opacity-40"
                  )}
                >
                  <AgentIcon
                    agentType={agent.agent_type}
                    className={phone ? "size-5" : "size-4"}
                  />
                  {notReady ? (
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
