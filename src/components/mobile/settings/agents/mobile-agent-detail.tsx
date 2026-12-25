"use client"

import { useTranslations } from "next-intl"

import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import { cn } from "@/lib/utils"

import { MobileSettingsBar } from "../mobile-settings-bar"
import { MobileAgentsLoading } from "./mobile-agents-loading"

/**
 * An agent's details on the phone, a screen of their own: ← back to the
 * list (one step back through history) and the agent's name over the page's
 * own details, which scroll inside the bounded host and keep their save
 * bars.
 *
 * One of its accounts is a level further: a screen over this one, which the
 * Accounts section in the details draws into `accountScreen`
 * (`MobileAgentAccounts`). The details stay under it, out of reach, with
 * their scroll position.
 */
export function MobileAgentDetail({
  parts,
  onBack,
  accountOpen,
  accountScreen,
}: {
  parts: AgentSettingsParts
  onBack: () => void
  /** The address names one of the agent's accounts. */
  accountOpen: boolean
  /** Takes the element an account's screen is drawn into. */
  accountScreen: (element: HTMLElement | null) => void
}) {
  const tShell = useTranslations("SettingsShell")
  const selected = parts.list.find((item) => item.agentType === parts.selected)
  // While the agents load there is no section yet to draw an account.
  const covered = accountOpen && !parts.loading && parts.detail !== null
  return (
    <>
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div
          inert={covered || undefined}
          className={cn("flex min-h-0 flex-1 flex-col", covered && "invisible")}
        >
          <MobileSettingsBar
            title={selected?.name ?? tShell("nav.agents")}
            onBack={onBack}
            nested
          />
          <div className="min-h-0 flex-1">
            {parts.loading ? <MobileAgentsLoading /> : parts.detail}
          </div>
        </div>
        <div
          ref={accountScreen}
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
