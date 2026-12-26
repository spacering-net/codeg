"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"

import {
  ModelIdInputWithFetch,
  ModelIdListField,
} from "@/components/settings/provider-models"
import { useProviderModels } from "@/hooks/use-provider-models"

import {
  GROK_DEFAULT_BASE_URL,
  grokEndpointChange,
  grokEndpointOf,
  grokReasoningEffortChoices,
  toggleGrokReasoningEffort,
  type GrokEndpoint,
} from "../grok"
import { ownKey } from "../own-key"
import { useAgentPage } from "../use-agents"
import {
  WayChips,
  WayDialog,
  WayField,
  WaySecret,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

/** Which of Grok's ways the launch leaves in place; the CLI doesn't read it. */
const AUTH_MODE = "GROK_AUTH_MODE"

export function GrokEndpointWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const tModels = useTranslations("ProviderModels")
  const { agent, writeEnv, writeConfig } = useAgentPage()
  const stored = grokEndpointOf(agent.grok_settings)
  const [form, setForm] = useState(stored)
  const set = (patch: Partial<GrokEndpoint>) => setForm({ ...form, ...patch })
  const listed = useProviderModels({
    protocol: form.apiBackend === "messages" ? "anthropic" : "openai",
    baseUrl: form.baseUrl.trim() || GROK_DEFAULT_BASE_URL,
    ...ownKey(agent.agent_type, form.apiKey),
  })
  const store = async (next: GrokEndpoint) => {
    await writeConfig(
      agent.agent_type,
      (now) => ({
        params: {
          grok_structured: grokEndpointChange(now.grok_settings, next),
        },
      }),
      false
    )
    await writeEnv(
      agent.agent_type,
      { [AUTH_MODE]: next.modelId.trim() ? "custom" : null },
      false
    )
  }

  return (
    <WayDialog
      title={t("ways.grok.title")}
      description={t("ways.grok.description")}
      form={form}
      problem={form.modelId.trim() ? null : t("ways.needsModel")}
      onSave={() => store(form)}
      onRemove={
        stored.modelId ? () => store({ ...stored, modelId: "" }) : undefined
      }
      onClose={onClose}
    >
      <WayText
        label={t("ways.address")}
        value={form.baseUrl}
        onChange={(baseUrl) => set({ baseUrl })}
        placeholder={t("grok.customBaseUrlPlaceholder")}
      />
      <WaySelect
        label={t("grok.customApiBackendLabel")}
        value={form.apiBackend}
        options={[
          { value: "responses", label: t("grok.backendResponses") },
          {
            value: "chat_completions",
            label: t("grok.backendChatCompletions"),
          },
          { value: "messages", label: t("grok.backendMessages") },
        ]}
        onChange={(apiBackend) => set({ apiBackend })}
      />
      <WaySecret
        label={t("ways.key")}
        hint={t("grok.customApiKeyHint")}
        value={form.apiKey}
        stored={stored.apiKey}
        onChange={(apiKey) => set({ apiKey })}
        placeholder="xai-..."
      />
      <WayField
        label={t("grok.customModelIdLabel")}
        hint={t("grok.customModelIdHint")}
      >
        {(id) => (
          <ModelIdInputWithFetch
            id={id}
            value={form.modelId}
            onChange={(modelId) => set({ modelId })}
            state={listed}
            placeholder={t("grok.customModelIdPlaceholder")}
          />
        )}
      </WayField>
      <ModelIdListField
        ids={form.extraModels}
        onChange={(extraModels) => set({ extraModels })}
        state={listed}
        title={tModels("grokList.title")}
        hint={tModels("grokList.hint")}
      />
      <WayText
        label={t("grok.customContextWindowLabel")}
        hint={t("grok.customContextWindowHint")}
        value={form.contextWindow}
        onChange={(contextWindow) =>
          set({ contextWindow: contextWindow.replace(/\D/g, "") })
        }
        placeholder="500000"
      />
      {/* Without levels from here or from Grok's own catalog, which never asks
          this address, the composer has no effort selector for the model. */}
      <WayChips
        label={t("grok.customReasoningEffortsLabel")}
        hint={
          form.reasoningEfforts.length === 0
            ? t("grok.customReasoningEffortsEmptyHint")
            : t("grok.customReasoningEffortsHint")
        }
        choices={grokReasoningEffortChoices(form.reasoningEfforts)}
        picked={form.reasoningEfforts}
        onToggle={(level) =>
          set({
            reasoningEfforts: toggleGrokReasoningEffort(
              form.reasoningEfforts,
              level
            ),
          })
        }
      />
    </WayDialog>
  )
}
