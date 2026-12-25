"use client"

import { UserRound } from "lucide-react"
import { useTranslations } from "next-intl"

import { SettingRow } from "@/components/shared/setting-card"

import {
  AgentInstanceSelect,
  useAgentInstanceChoices,
  type AgentInstanceSelectProps,
} from "./agent-instance-select"

/**
 * {@link AgentInstanceSelect} as a row of the agent's settings card, under
 * the agent's own: there only while the agent has two accounts or more.
 */
export function AgentInstanceRow({
  kind,
  value,
  onChange,
  disabled,
}: Pick<AgentInstanceSelectProps, "kind" | "value" | "onChange" | "disabled">) {
  const t = useTranslations("AgentInstancePicker")
  const { shown } = useAgentInstanceChoices(kind, value)
  if (!shown) return null
  return (
    <SettingRow
      icon={UserRound}
      title={t("label")}
      description={t("hint")}
      control={
        <AgentInstanceSelect
          kind={kind}
          value={value}
          onChange={onChange}
          disabled={disabled}
        />
      }
    />
  )
}
