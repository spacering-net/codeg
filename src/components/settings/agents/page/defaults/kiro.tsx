"use client"

import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"

import { isVariableOn, variableSwitch } from "../env"
import { SelectSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"

/** Passed to `kiro-cli` as `--trust-all-tools`. */
const TRUST_ALL_TOOLS = "KIRO_TRUST_ALL_TOOLS"

export function KiroDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv } = useAgentPage()
  const trustAll = isVariableOn(agent.env, TRUST_ALL_TOOLS)

  return (
    <SettingCard>
      <SelectSetting
        title={t("kiro.permissionModeLabel")}
        description={
          trustAll
            ? t("kiro.permissionModeTrustAllHint")
            : t("kiro.permissionModeAskHint")
        }
        value={trustAll ? "trust_all" : "ask"}
        options={[
          { value: "ask", label: t("kiro.permissionModeAsk") },
          { value: "trust_all", label: t("kiro.permissionModeTrustAll") },
        ]}
        onChange={(mode) =>
          void save(
            writeEnv(
              agent.agent_type,
              variableSwitch(TRUST_ALL_TOOLS, mode === "trust_all")
            )
          )
        }
      />
    </SettingCard>
  )
}
