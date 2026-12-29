"use client"

import { useRef } from "react"
import { useTranslations } from "next-intl"

import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import { useReleaseEditing } from "@/hooks/use-release-editing"
import { cn } from "@/lib/utils"

import { MobileSettingsBar } from "../mobile-settings-bar"
import { MobileAgentsLoading } from "./mobile-agents-loading"

/**
 * An agent's settings on the phone, a screen of their own: ← back to the
 * agents (one step back through history) and the agent's name, over the
 * page's own settings of it.
 *
 * One of its sources is a level further: a screen over this one, which the
 * sources in the settings draw into `sourceScreen` (`MobileAgentSources`).
 * The settings stay under it, out of reach, with their scroll position.
 */
export function MobileAgentDetail({
  parts,
  onBack,
  sourceOpen,
  sourceScreen,
}: {
  parts: AgentSettingsParts
  onBack: () => void
  /** The address names one of the agent's sources. */
  sourceOpen: boolean
  /** Takes the element a source's screen is drawn into. */
  sourceScreen: (element: HTMLElement | null) => void
}) {
  const tShell = useTranslations("SettingsShell")
  // While the agents load there is nothing yet to draw a source.
  const detail = parts.loading ? null : parts.detail
  const covered = sourceOpen && detail !== null
  const below = useRef<HTMLDivElement | null>(null)
  useReleaseEditing(below, covered)
  return (
    <>
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div
          ref={below}
          inert={covered || undefined}
          className={cn("flex min-h-0 flex-1 flex-col", covered && "invisible")}
        >
          <MobileSettingsBar
            title={detail?.name ?? tShell("nav.agents")}
            onBack={onBack}
            nested
          />
          {/* The name is in the bar already. */}
          <div className="min-h-0 flex-1 [&_[data-agent-header]]:hidden">
            {detail ? detail.content : <MobileAgentsLoading />}
          </div>
        </div>
        <div
          ref={sourceScreen}
          hidden={!covered}
          className={cn(
            "absolute inset-0 flex-col bg-background",
            covered && "flex"
          )}
        />
      </div>
      {parts.dialogs}
    </>
  )
}
