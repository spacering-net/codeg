"use client"

import { useCallback, useEffect } from "react"
import { useTranslations } from "next-intl"

import { AcpAgentSettings } from "@/components/settings/acp-agent-settings"
import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import { AgentSettingsSplitLayout } from "@/components/settings/agents/agent-settings-split-layout"
import type { AgentType } from "@/lib/types"

import { useMobileLayout } from "../../mobile-layout"
import { MobileSettingsBar } from "../mobile-settings-bar"
import type { PhoneSettingsSectionProps } from "../mobile-settings-sections"
import { MobileAgentDetail } from "./mobile-agent-detail"
import { MobileAgentList } from "./mobile-agent-list"

/**
 * Settings → Agents on the phone: the desktop's page (`AcpAgentSettings`),
 * one instance for as long as the screen is up, laid out a level at a time —
 * the agents, then one agent's details (`sub`, its type), a history entry
 * of its own so back leads out of it. The page keeps the drafts and checks,
 * so leaving the details and coming back loses nothing.
 *
 * On a wide screen (an iPad across) the page keeps the desktop's layout,
 * the list beside the details; choosing another agent there swaps the
 * entry's `sub` rather than adding one.
 */
export default function MobileSettingsAgents({
  sub,
  openSub,
  replaceSub,
  back,
}: PhoneSettingsSectionProps) {
  const wide = useMobileLayout() === "wide"

  const onSelectAgent = useCallback(
    (agentType: AgentType | null) => {
      // `null`: the agent shown went away (a custom agent removed) — the
      // list in its place. Not a step back: details opened straight from a
      // link have no list entry under them, and back would leave the page.
      if (agentType === null) replaceSub(null)
      else if (wide && sub !== null) replaceSub(agentType)
      else openSub(agentType)
    },
    [openSub, replaceSub, sub, wide]
  )

  const renderLayout = useCallback(
    (parts: AgentSettingsParts) => (
      <MobileAgentsLayout
        parts={parts}
        sub={sub}
        wide={wide}
        back={back}
        replaceSub={replaceSub}
      />
    ),
    [back, replaceSub, sub, wide]
  )

  return (
    <AcpAgentSettings
      selectedAgentType={sub}
      onSelectAgent={onSelectAgent}
      renderLayout={renderLayout}
    />
  )
}

function MobileAgentsLayout({
  parts,
  sub,
  wide,
  back,
  replaceSub,
}: {
  parts: AgentSettingsParts
  sub: string | null
  wide: boolean
  back: () => void
  replaceSub: (sub: string | null) => void
}) {
  // `sub` comes from the address unchecked: once the agents are in, one
  // that is not among them falls back to the list, in place.
  const unknown =
    sub !== null &&
    !parts.loading &&
    !parts.list.some((item) => item.agentType === sub)
  useEffect(() => {
    if (unknown) replaceSub(null)
  }, [replaceSub, unknown])

  if (wide) return <MobileAgentsSplit parts={parts} back={back} />
  if (sub !== null && !unknown) {
    return <MobileAgentDetail parts={parts} onBack={back} />
  }
  return <MobileAgentList parts={parts} onBack={back} />
}

/** The desktop's list beside the details, under the page's header; with no
 *  agent chosen yet, the details' side asks for one. */
function MobileAgentsSplit({
  parts,
  back,
}: {
  parts: AgentSettingsParts
  back: () => void
}) {
  const t = useTranslations("MobileAgentSettings")
  const tShell = useTranslations("SettingsShell")
  // With no agents at all, the layout's own "no agent" stands.
  const chooseAgent =
    parts.list.length > 0 ? (
      <div className="flex h-full items-center justify-center p-4 text-center text-xs text-muted-foreground">
        {t("chooseAgent")}
      </div>
    ) : null
  return (
    <>
      <MobileSettingsBar title={tShell("nav.agents")} onBack={back} />
      <div className="min-h-0 flex-1">
        <AgentSettingsSplitLayout
          parts={{ ...parts, detail: parts.detail ?? chooseAgent }}
        />
      </div>
    </>
  )
}
