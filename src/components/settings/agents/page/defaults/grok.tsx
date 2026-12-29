"use client"

import { useTranslations } from "next-intl"

import { SettingCard } from "@/components/shared/setting-card"

import { grokDefaultsChange, parsePercent } from "../grok"
import { SelectSetting, TextSetting } from "../setting-fields"
import { useAgentPage } from "../use-agents"

export function GrokDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, save, writeConfig } = useAgentPage()
  const held = agent.grok_settings

  const write = (
    patch: Parameters<typeof grokDefaultsChange>[1],
    eager?: boolean
  ) =>
    writeConfig(
      agent.agent_type,
      (now) => {
        const { config, shown } = grokDefaultsChange(now.grok_settings, patch)
        return {
          params: { grok_structured: config },
          known: { grok_settings: shown },
        }
      },
      eager
    )

  return (
    <SettingCard>
      <SelectSetting
        title={t("grok.permissionModeLabel")}
        value={held?.permission_mode ?? ""}
        options={[
          { value: "", label: t("grok.optionDefault") },
          { value: "default", label: t("grok.permissionDefault") },
          { value: "acceptEdits", label: t("grok.permissionAcceptEdits") },
          { value: "auto", label: t("grok.permissionAuto") },
          {
            value: "bypassPermissions",
            label: t("grok.permissionAlwaysApprove"),
          },
        ]}
        onChange={(mode) => void save(write({ permission_mode: mode || null }))}
      />
      <SelectSetting
        title={t("grok.reasoningEffortLabel")}
        value={held?.default_reasoning_effort ?? ""}
        options={[
          { value: "", label: t("grok.optionDefault") },
          { value: "low", label: t("grok.effortLow") },
          { value: "medium", label: t("grok.effortMedium") },
          { value: "high", label: t("grok.effortHigh") },
          { value: "xhigh", label: t("grok.effortXhigh") },
        ]}
        onChange={(effort) =>
          void save(write({ default_reasoning_effort: effort || null }))
        }
      />
      <TextSetting
        field="grok-auto-compact"
        title={t("grok.autoCompactLabel")}
        description={t("grok.autoCompactHint")}
        stored={held?.auto_compact_threshold_percent?.toString() ?? ""}
        placeholder="85"
        short
        check={(text) =>
          parsePercent(text) === undefined ? t("fields.notAPercentage") : null
        }
        write={(text) =>
          write(
            { auto_compact_threshold_percent: parsePercent(text) ?? null },
            false
          )
        }
      />
    </SettingCard>
  )
}
