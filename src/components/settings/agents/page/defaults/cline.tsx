"use client"

import { useTranslations } from "next-intl"

import { ModelIdListField } from "@/components/settings/provider-models"
import { useProviderModels } from "@/hooks/use-provider-models"

import {
  CLINE_CUSTOM_MODEL_PROVIDER,
  clineConfigOf,
  clineConfigText,
  type ClineConfig,
} from "../cline"
import { ownKey } from "../own-key"
import { useAgentPage } from "../use-agents"
import { OwnModel } from "./own-models"

export function ClineDefaults() {
  const t = useTranslations("ProviderModels")
  const { agent, save, writeConfig } = useAgentPage()
  const config = clineConfigOf(agent.config_json)
  const compatible = config.provider === CLINE_CUSTOM_MODEL_PROVIDER
  const listed = useProviderModels(
    compatible
      ? {
          protocol: "openai",
          baseUrl: config.baseUrl,
          ...ownKey(agent.agent_type, config.apiKey),
        }
      : null
  )

  const change = (patch: Partial<ClineConfig>) =>
    void save(
      writeConfig(agent.agent_type, (now) => {
        const text = clineConfigText({
          ...clineConfigOf(now.config_json),
          ...patch,
        })
        return { params: { config_json: text }, known: { config_json: text } }
      })
    )

  return (
    <OwnModel value={config.model} onChange={(model) => change({ model })}>
      {compatible ? (
        <div className="p-3">
          <ModelIdListField
            title={t("clineList.title")}
            hint={t("clineList.hint")}
            ids={config.models ?? []}
            onChange={(models) => change({ models })}
            state={listed}
          />
        </div>
      ) : null}
    </OwnModel>
  )
}
