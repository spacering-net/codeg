"use client"

import { useTranslations } from "next-intl"

import { SettingRow } from "@/components/shared/setting-card"

import { SourceIcon } from "./source-icon"
import {
  SourceSelect,
  useSourceChoices,
  type SourceSelectProps,
} from "./source-select"

/**
 * {@link SourceSelect} as a row of the agent's settings card, under the
 * agent's own: there only while the agent has two sources or more.
 */
export function SourceRow({
  kind,
  value,
  onChange,
  disabled,
}: Pick<SourceSelectProps, "kind" | "value" | "onChange" | "disabled">) {
  const t = useTranslations("Sources.picker")
  const { shown } = useSourceChoices(kind, value)
  if (!shown) return null
  return (
    <SettingRow
      icon={SourceIcon}
      title={t("label")}
      description={t("hint")}
      control={
        <SourceSelect
          kind={kind}
          value={value}
          onChange={onChange}
          disabled={disabled}
        />
      }
    />
  )
}
