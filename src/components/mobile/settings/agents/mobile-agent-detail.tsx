"use client"

import { useTranslations } from "next-intl"

import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"

import { MobileSettingsBar } from "../mobile-settings-bar"
import { MobileAgentsLoading } from "./mobile-agents-loading"

/**
 * An agent's details on the phone, a screen of their own: ← back to the
 * list (one step back through history) and the agent's name over the page's
 * own details, which scroll inside the bounded host and keep their save
 * bars.
 */
export function MobileAgentDetail({
  parts,
  onBack,
}: {
  parts: AgentSettingsParts
  onBack: () => void
}) {
  const tShell = useTranslations("SettingsShell")
  const selected = parts.list.find((item) => item.agentType === parts.selected)
  return (
    <>
      <MobileSettingsBar
        title={selected?.name ?? tShell("nav.agents")}
        onBack={onBack}
        nested
      />
      <div className="min-h-0 flex-1">
        {parts.loading ? <MobileAgentsLoading /> : parts.detail}
      </div>
      {parts.dialogs}
    </>
  )
}
