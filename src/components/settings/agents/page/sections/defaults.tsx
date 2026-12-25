"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"

import { AgentPanelCard } from "@/components/settings/agent-panel-layout"
import { ClaudePickerModelsField } from "@/components/settings/claude-model-fields"
import { ModelIdInputWithFetch } from "@/components/settings/provider-models"
import { Input } from "@/components/ui/input"
import type { ProviderModelsState } from "@/hooks/use-provider-models"

import type { AgentDraft } from "../agent-draft"
import type { ImportantConfigKey } from "../important-fields"

/**
 * The "Defaults for new sessions" section: what an agent starts a session
 * with. A running session keeps what it started with, which the hint says
 * once for the whole section.
 */
export function AgentDefaultsSection({ children }: { children?: ReactNode }) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <>
      <p className="text-2xs text-muted-foreground">
        {t("defaultsSection.hint")}
      </p>
      {children}
    </>
  )
}

const CLAUDE_MODEL_FIELDS: ReadonlyArray<{
  key: ImportantConfigKey & keyof AgentDraft
  label:
    | "claude.mainModel"
    | "claude.reasoningModel"
    | "claude.haikuDefaultModel"
    | "claude.sonnetDefaultModel"
    | "claude.opusDefaultModel"
    | "claude.fableDefaultModel"
  placeholder: string
}> = [
  {
    key: "claudeMainModel",
    label: "claude.mainModel",
    placeholder: "claude-sonnet-5-6",
  },
  {
    key: "claudeReasoningModel",
    label: "claude.reasoningModel",
    placeholder: "claude-opus-5-6",
  },
  {
    key: "claudeDefaultHaikuModel",
    label: "claude.haikuDefaultModel",
    placeholder: "claude-haiku-5-5",
  },
  {
    key: "claudeDefaultSonnetModel",
    label: "claude.sonnetDefaultModel",
    placeholder: "claude-sonnet-5-6",
  },
  {
    key: "claudeDefaultOpusModel",
    label: "claude.opusDefaultModel",
    placeholder: "claude-opus-5-6",
  },
  {
    key: "claudeDefaultFableModel",
    label: "claude.fableDefaultModel",
    placeholder: "claude-fable-5-2",
  },
]

export interface ClaudeModelDefaultsProps {
  /** Claude Code's draft. */
  value: AgentDraft
  /** A model field changed: the page writes it into the draft's env and
   *  native config together. */
  onChange: (key: ImportantConfigKey, value: string) => void
  /** The extra /model rows changed (the bound provider's list while a
   *  provider is bound, else Codeg's own). */
  onPickerChange: (ids: string[]) => void
  /** The gateway's or bound provider's models, for suggestions. */
  models: ProviderModelsState | null
}

/** Claude Code's model slots, its custom /model option and extra rows. */
export function ClaudeModelDefaults({
  value,
  onChange,
  onPickerChange,
  models,
}: ClaudeModelDefaultsProps) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <AgentPanelCard>
      <div className="grid gap-3 md:grid-cols-2">
        {CLAUDE_MODEL_FIELDS.map((field) => (
          <div key={field.key} className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t(field.label)}
            </label>
            <ModelIdInputWithFetch
              value={value[field.key]}
              onChange={(next) => onChange(field.key, next)}
              state={models}
              placeholder={field.placeholder}
            />
          </div>
        ))}
      </div>
      <p className="text-2xs text-muted-foreground">{t("modelHintDefault")}</p>
      <div className="space-y-2 border-t border-border/60 pt-3">
        <div className="grid gap-3 md:grid-cols-2">
          <div className="space-y-1.5 md:col-span-2">
            <label className="text-2xs text-muted-foreground">
              {t("claude.customModelOption")}
            </label>
            <ModelIdInputWithFetch
              value={value.claudeCustomModelOption}
              onChange={(next) => onChange("claudeCustomModelOption", next)}
              state={models}
              placeholder="my-gateway/claude-opus-5-6"
            />
          </div>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("claude.customModelOptionName")}
            </label>
            <Input
              value={value.claudeCustomModelOptionName}
              onChange={(event) =>
                onChange("claudeCustomModelOptionName", event.target.value)
              }
              placeholder="Gateway Opus"
            />
          </div>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("claude.customModelOptionDescription")}
            </label>
            <Input
              value={value.claudeCustomModelOptionDescription}
              onChange={(event) =>
                onChange(
                  "claudeCustomModelOptionDescription",
                  event.target.value
                )
              }
              placeholder="Routed via custom gateway"
            />
          </div>
        </div>
        <p className="text-2xs text-muted-foreground">
          {t("claude.customModelOptionHint")}
        </p>
      </div>
      {value.claudeAuthMode !== "official_subscription" && (
        <div className="space-y-2 border-t border-border/60 pt-3">
          <ClaudePickerModelsField
            ids={
              value.claudeAuthMode === "model_provider"
                ? value.providerPickerModels
                : value.claudePickerModels
            }
            onChange={onPickerChange}
            state={models}
          />
        </div>
      )}
    </AgentPanelCard>
  )
}

export interface DefaultModelFieldProps {
  /** The draft's model (`draft.model`). */
  value: string
  onChange: (value: string) => void
  /** A bound provider sets the model. */
  readOnly?: boolean
}

/** The one model field of an agent edited by the generic editor. */
export function DefaultModelField({
  value,
  onChange,
  readOnly = false,
}: DefaultModelFieldProps) {
  return (
    <AgentPanelCard>
      <div className="space-y-1.5">
        <label className="text-2xs text-muted-foreground">Model</label>
        <Input
          value={value}
          readOnly={readOnly}
          onChange={(event) => onChange(event.target.value)}
          placeholder="gpt-6.3-astra / claude-sonnet-5-6 / gemini-3.1-pro-preview"
        />
      </div>
    </AgentPanelCard>
  )
}
