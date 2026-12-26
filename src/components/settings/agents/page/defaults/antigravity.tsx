"use client"

import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"

import {
  AGY_DISABLE_TELEMETRY,
  AGY_SANDBOX,
  AGY_SKIP_PERMISSIONS,
  AGY_USE_CREDITS,
  antigravityKeyMethodOf,
  antigravityUsesCredits,
} from "../antigravity"
import { isVariableOn, variableSwitch } from "../env"
import { SelectSetting, SwitchSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"
import { useSettingsFile } from "../use-settings-file"

export function AntigravityDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeEnv } = useAgentPage()
  const change = useSettingsFile()
  const turbo = isVariableOn(agent.env, AGY_SKIP_PERMISSIONS)
  const setVariable = (key: string, on: boolean) =>
    void save(writeEnv(agent.agent_type, variableSwitch(key, on)))

  return (
    <>
      <SettingCard>
        <SelectSetting
          title={t("antigravity.permissionModeLabel")}
          description={
            turbo
              ? t("antigravity.permissionModeTurboHint")
              : t("antigravity.permissionModeDefaultHint")
          }
          value={turbo ? "turbo" : "default"}
          options={[
            {
              value: "default",
              label: t("antigravity.permissionModeDefault"),
            },
            { value: "turbo", label: t("antigravity.permissionModeTurbo") },
          ]}
          onChange={(mode) =>
            setVariable(AGY_SKIP_PERMISSIONS, mode === "turbo")
          }
        />
        <SwitchSetting
          title={t("antigravity.sandboxLabel")}
          description={t("antigravity.sandboxHint")}
          checked={isVariableOn(agent.env, AGY_SANDBOX)}
          onChange={(on) => setVariable(AGY_SANDBOX, on)}
        />
      </SettingCard>
      <SettingCard>
        {/* Credits belong to a Google account; a key is billed by Google
            Cloud. */}
        {antigravityKeyMethodOf(agent) === null ? (
          <SwitchSetting
            title={t("antigravity.aiCreditsLabel")}
            description={t("antigravity.aiCreditsHint")}
            checked={antigravityUsesCredits(agent)}
            onChange={(on) =>
              void save(change(() => ({ config: { [AGY_USE_CREDITS]: on } })))
            }
          />
        ) : null}
        <SwitchSetting
          title={t("antigravity.telemetryTitle")}
          description={t("antigravity.telemetryHint")}
          checked={isVariableOn(agent.env, AGY_DISABLE_TELEMETRY)}
          onChange={(on) => setVariable(AGY_DISABLE_TELEMETRY, on)}
        />
      </SettingCard>
    </>
  )
}
