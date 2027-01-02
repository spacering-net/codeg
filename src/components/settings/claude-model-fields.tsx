"use client"

import { useId, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import {
  ModelIdInputWithFetch,
  ModelIdListField,
} from "@/components/settings/provider-models"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import type { ProviderModelsState } from "@/hooks/use-provider-models"
import type { ClaudeProviderModel } from "@/lib/types"

/** The extra rows codeg adds to Claude Code's /model picker, for codeg's own
 *  sessions. */
export function ClaudePickerModelsField({
  ids,
  onChange,
  state,
}: {
  ids: string[]
  onChange: (ids: string[]) => void
  /** The provider's models; `null` where they cannot be fetched. */
  state: ProviderModelsState | null
}) {
  const t = useTranslations("ProviderModels.claudePicker")
  return (
    <ModelIdListField
      ids={ids}
      onChange={onChange}
      state={state}
      title={t("title")}
      hint={t("hint")}
    />
  )
}

/** What Claude Code asks for by name, and the label it has here. */
const TIERS = [
  { key: "main", label: "mainModel" },
  { key: "reasoning", label: "reasoningModel" },
  { key: "haiku", label: "haikuDefaultModel" },
  { key: "sonnet", label: "sonnetDefaultModel" },
  { key: "opus", label: "opusDefaultModel" },
  { key: "fable", label: "fableDefaultModel" },
] as const

const CUSTOM_TEXTS = [
  { key: "customOptionName", label: "customModelOptionName" },
  { key: "customOptionDescription", label: "customModelOptionDescription" },
] as const

/**
 * Which of a provider's models stands for each of Claude's own, and what
 * /model offers besides. An empty one is left to Claude Code.
 */
export function ClaudeModelTable({
  value,
  onChange,
  state,
}: {
  value: ClaudeProviderModel
  onChange: (value: ClaudeProviderModel) => void
  /** The provider's models; `null` where they cannot be fetched. */
  state: ProviderModelsState | null
}) {
  const t = useTranslations("AcpAgentSettings.claude")
  const id = useId()
  const model = (
    key: (typeof TIERS)[number]["key"] | "customOption",
    label: string
  ) => (
    <Slot key={key} id={`${id}-${key}`} label={label}>
      <ModelIdInputWithFetch
        id={`${id}-${key}`}
        value={value[key] ?? ""}
        onChange={(next) => onChange({ ...value, [key]: next })}
        state={state}
      />
    </Slot>
  )
  return (
    <div className="@container space-y-4">
      <div className="grid gap-3 @md:grid-cols-2">
        {TIERS.map(({ key, label }) => model(key, t(label)))}
      </div>
      <div className="space-y-2 border-t border-border/60 pt-3">
        <div className="grid gap-3 @md:grid-cols-2">
          {model("customOption", t("customModelOption"))}
          {CUSTOM_TEXTS.map(({ key, label }) => (
            <Slot key={key} id={`${id}-${key}`} label={t(label)}>
              <Input
                id={`${id}-${key}`}
                value={value[key] ?? ""}
                onChange={(event) =>
                  onChange({ ...value, [key]: event.target.value })
                }
              />
            </Slot>
          ))}
        </div>
        <p className="text-xs leading-5 text-muted-foreground">
          {t("customModelOptionHint")}
        </p>
      </div>
      <div className="border-t border-border/60 pt-3">
        <ClaudePickerModelsField
          ids={value.pickerModels ?? []}
          onChange={(ids) => onChange({ ...value, pickerModels: ids })}
          state={state}
        />
      </div>
    </div>
  )
}

function Slot({
  id,
  label,
  children,
}: {
  id: string
  label: string
  children: ReactNode
}) {
  return (
    <div className="grid content-start gap-1.5">
      <Label htmlFor={id} className="text-xs font-normal text-muted-foreground">
        {label}
      </Label>
      {children}
    </div>
  )
}
