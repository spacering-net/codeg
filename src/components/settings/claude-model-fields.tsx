"use client"

import { useTranslations } from "next-intl"

import { ModelIdListField } from "@/components/settings/provider-models"
import type { ProviderModelsState } from "@/hooks/use-provider-models"

/** The extra rows codeg adds to Claude Code's /model picker, for codeg's own
 *  sessions. */
export function ClaudePickerModelsField({
  ids,
  onChange,
  state,
  readOnly = false,
}: {
  ids: string[]
  onChange: (ids: string[]) => void
  /** The provider's models; `null` where they cannot be fetched. */
  state: ProviderModelsState | null
  /** The ids come from a bound provider and are edited there. */
  readOnly?: boolean
}) {
  const t = useTranslations("ProviderModels.claudePicker")
  return (
    <ModelIdListField
      ids={ids}
      onChange={onChange}
      state={state}
      readOnly={readOnly}
      title={t("title")}
      hint={readOnly ? t("managedByProvider") : t("hint")}
    />
  )
}
