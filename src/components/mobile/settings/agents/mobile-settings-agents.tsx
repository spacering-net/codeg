"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"

import { AcpAgentSettings } from "@/components/settings/acp-agent-settings"
import {
  AgentAccountsLayoutProvider,
  type AgentAccountsLayoutOptions,
  type AgentAccountsParts,
} from "@/components/settings/agents/accounts"
import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import { AgentSettingsSplitLayout } from "@/components/settings/agents/agent-settings-split-layout"
import type { AgentType } from "@/lib/types"

import { useMobileLayout } from "../../mobile-layout"
import { MobileSettingsBar } from "../mobile-settings-bar"
import type { PhoneSettingsSectionProps } from "../mobile-settings-sections"
import { accountSub, agentLevelsOf } from "./agent-levels"
import { MobileAgentAccounts } from "./mobile-agent-accounts"
import { MobileAgentDetail } from "./mobile-agent-detail"
import { MobileAgentList } from "./mobile-agent-list"

/**
 * Settings → Agents on the phone: the desktop's page (`AcpAgentSettings`),
 * one instance for as long as the screen is up, laid out a level at a time —
 * the agents, then one agent's details (`sub`, its type), then one of its
 * accounts (`sub=<kind>/<instance>`), each a history entry of its own so back
 * leads out of it. The page keeps the drafts and checks, so leaving the
 * details and coming back loses nothing.
 *
 * On a wide screen (an iPad across) the page keeps the desktop's layout,
 * the list beside the details; choosing another agent there, or opening an
 * account under its row, swaps the entry's `sub` rather than adding one.
 */
export default function MobileSettingsAgents({
  sub,
  openSub,
  replaceSub,
  back,
}: PhoneSettingsSectionProps) {
  const wide = useMobileLayout() === "wide"
  const { kind, instance } = agentLevelsOf(sub)
  // Where the agent's details have an account's screen drawn.
  const [accountScreen, setAccountScreen] = useState<HTMLElement | null>(null)

  const onSelectAgent = useCallback(
    (agentType: AgentType | null) => {
      // `null`: the agent shown went away (a custom agent removed) — the
      // list in its place. Not a step back: details opened straight from a
      // link have no list entry under them, and back would leave the page.
      if (agentType === null) replaceSub(null)
      // The agent shown, tapped again beside its details: an account open
      // in them stays open.
      else if (agentType === kind) return
      else if (wide && kind !== null) replaceSub(agentType)
      else openSub(agentType)
    },
    [kind, openSub, replaceSub, wide]
  )

  // Out of an account in place: it went away, or there is none of that name.
  const closeAccount = useCallback(() => replaceSub(kind), [kind, replaceSub])
  const accounts = useMemo<AgentAccountsLayoutOptions>(
    () => ({
      selectedInstance: instance,
      onSelectInstance: (id) => {
        if (id === null || kind === null) closeAccount()
        else if (wide) replaceSub(accountSub(kind, id))
        else openSub(accountSub(kind, id))
      },
      renderLayout: (parts: AgentAccountsParts) => (
        <MobileAgentAccounts
          parts={parts}
          instance={instance}
          wide={wide}
          screen={accountScreen}
          onBack={back}
          onUnknown={closeAccount}
        />
      ),
    }),
    [
      accountScreen,
      back,
      closeAccount,
      instance,
      kind,
      openSub,
      replaceSub,
      wide,
    ]
  )

  const renderLayout = useCallback(
    (parts: AgentSettingsParts) => (
      <MobileAgentsLayout
        parts={parts}
        kind={kind}
        accountOpen={instance !== null}
        accountScreen={setAccountScreen}
        wide={wide}
        back={back}
        replaceSub={replaceSub}
      />
    ),
    [back, instance, kind, replaceSub, wide]
  )

  return (
    <AgentAccountsLayoutProvider value={accounts}>
      <AcpAgentSettings
        selectedAgentType={kind}
        onSelectAgent={onSelectAgent}
        renderLayout={renderLayout}
      />
    </AgentAccountsLayoutProvider>
  )
}

function MobileAgentsLayout({
  parts,
  kind,
  accountOpen,
  accountScreen,
  wide,
  back,
  replaceSub,
}: {
  parts: AgentSettingsParts
  kind: AgentType | null
  accountOpen: boolean
  accountScreen: (element: HTMLElement | null) => void
  wide: boolean
  back: () => void
  replaceSub: (sub: string | null) => void
}) {
  // `sub` comes from the address unchecked: once the agents are in, one
  // that is not among them falls back to the list, in place. (An account
  // that is not among the agent's falls back to the agent, by the section.)
  const unknown =
    kind !== null &&
    !parts.loading &&
    !parts.list.some((item) => item.agentType === kind)
  useEffect(() => {
    if (unknown) replaceSub(null)
  }, [replaceSub, unknown])

  if (wide) return <MobileAgentsSplit parts={parts} back={back} />
  if (kind !== null && !unknown) {
    return (
      <MobileAgentDetail
        parts={parts}
        onBack={back}
        accountOpen={accountOpen}
        accountScreen={accountScreen}
      />
    )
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
