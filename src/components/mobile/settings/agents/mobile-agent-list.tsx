"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { CircleArrowUp, Loader2, Plus, RefreshCw } from "lucide-react"

import type { AgentSettingsParts } from "@/components/settings/agents/agent-settings-parts"
import { ConfirmDialog } from "@/components/settings/agents/page/confirm-dialog"

import { MOBILE_ICON, MOBILE_ICON_BUTTON } from "../../mobile-metrics"
import { MobileSettingsBar } from "../mobile-settings-bar"
import { MobileAgentsLoading } from "./mobile-agents-loading"

/** The page's header, with what the desktop's toolbar does. The setup guide
 *  is a window of the desktop's: it isn't among them. */
export function MobileAgentsBar({
  parts,
  onBack,
}: {
  parts: AgentSettingsParts
  onBack: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const tShell = useTranslations("SettingsShell")
  const { upgradeAll } = parts
  // An arrow alone doesn't say that it starts them all.
  const [asking, setAsking] = useState(false)
  return (
    <MobileSettingsBar
      title={tShell("nav.agents")}
      onBack={onBack}
      actions={
        <>
          <button
            type="button"
            className={MOBILE_ICON_BUTTON}
            aria-label={t("list.recheckAll")}
            disabled={parts.loading || parts.rechecking}
            onClick={parts.recheckAll}
          >
            {parts.rechecking ? (
              <Loader2 className={`${MOBILE_ICON} animate-spin`} aria-hidden />
            ) : (
              <RefreshCw className={MOBILE_ICON} aria-hidden />
            )}
          </button>
          {upgradeAll ? (
            <button
              type="button"
              className={MOBILE_ICON_BUTTON}
              aria-label={t(
                upgradeAll.start ? "list.upgradeAllOf" : "list.upgradingAllOf",
                { count: upgradeAll.count }
              )}
              disabled={!upgradeAll.start}
              onClick={() => setAsking(true)}
            >
              {upgradeAll.start ? (
                <CircleArrowUp className={MOBILE_ICON} aria-hidden />
              ) : (
                <Loader2
                  className={`${MOBILE_ICON} animate-spin`}
                  aria-hidden
                />
              )}
            </button>
          ) : null}
          {asking && upgradeAll?.start ? (
            <ConfirmDialog
              title={t("list.upgradeAllOf", { count: upgradeAll.count })}
              description={t("list.upgradeAllHint")}
              confirm={t("list.action.update")}
              onConfirm={upgradeAll.start}
              onClose={() => setAsking(false)}
            />
          ) : null}
          <button
            type="button"
            className={MOBILE_ICON_BUTTON}
            aria-label={t("addCustomAgent")}
            disabled={parts.loading}
            onClick={parts.addCustomAgent}
          >
            <Plus className={MOBILE_ICON} aria-hidden />
          </button>
        </>
      }
    />
  )
}

/** The agents, scrolling. */
export function MobileAgentRows({ parts }: { parts: AgentSettingsParts }) {
  if (parts.loading) return <MobileAgentsLoading />
  return (
    <div className="h-full space-y-3 overflow-y-auto p-3">
      {parts.error}
      {parts.list}
    </div>
  )
}

/** The agents on the phone: the page's own list, each row opening the
 *  agent's settings on a screen of their own. */
export function MobileAgentList({
  parts,
  onBack,
}: {
  parts: AgentSettingsParts
  onBack: () => void
}) {
  return (
    <>
      <MobileAgentsBar parts={parts} onBack={onBack} />
      <div className="min-h-0 flex-1">
        <MobileAgentRows parts={parts} />
      </div>
      {parts.dialogs}
    </>
  )
}
