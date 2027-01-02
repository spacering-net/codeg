"use client"

import { useTranslations } from "next-intl"
import { TriangleAlert } from "lucide-react"

import { SwitchSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"

/** Codeg's own switch (`SKIP_VAR` in the drivers): on only by `true`. */
const SKIP_SAFETY_CHECKS = "CODEG_SKIP_SAFETY_CHECKS"
const ON = "true"

/** Whether Codeg allows what the agent still asks in the mode that lets
 *  everything through; while it does, what that risks is said under it. */
export function SafetyChecksSetting({ description }: { description: string }) {
  const t = useTranslations("AcpAgentSettings.safetyChecks")
  const { agent, writeEnv, save } = useAgentPage()
  const skipped = agent.env[SKIP_SAFETY_CHECKS]?.trim().toLowerCase() === ON

  return (
    <SwitchSetting
      title={t("skip")}
      description={description}
      checked={skipped}
      onChange={(on) =>
        void save(
          writeEnv(agent.agent_type, { [SKIP_SAFETY_CHECKS]: on ? ON : null })
        )
      }
    >
      {skipped ? (
        <div className="flex gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs leading-5 text-amber-700 dark:text-amber-300">
          <span className="flex h-5 shrink-0 items-center">
            <TriangleAlert className="size-3.5" aria-hidden="true" />
          </span>
          <p>{t("risk")}</p>
        </div>
      ) : null}
    </SwitchSetting>
  )
}
