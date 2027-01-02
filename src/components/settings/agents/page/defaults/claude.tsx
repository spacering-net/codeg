"use client"

import { useTranslations } from "next-intl"

import { ClaudeModelTable } from "@/components/settings/claude-model-fields"
import { SettingCard } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { useProviderModels } from "@/hooks/use-provider-models"
import { acpUpdateClaudeModelPicker } from "@/lib/api"
import type { ClaudeProviderModel } from "@/lib/types"

import {
  PROMPT_CACHE_KEY,
  SUBAGENT_PROMPT_CACHE_KEY,
  claudeFlagChange,
  claudeModelsChange,
  claudeSettings,
  promptCacheChange,
  promptSuggestionsChange,
  thinkingSummariesChange,
  type ClaudeFlag,
  type PromptCacheKey,
} from "../claude"
import { sameModelIds } from "../common"
import { ownKey } from "../own-key"
import { SaveRow, useSaveState } from "../save-row"
import { SwitchSetting } from "../setting-fields"
import { useFormDraft } from "../text-drafts"
import { useAgentPage, type EnvPatch } from "../use-agents"
import { useSettingsFile } from "../use-settings-file"
import { OwnModels } from "./own-models"
import { SafetyChecksSetting } from "./safety-checks"

export function ClaudeDefaults() {
  const t = useTranslations("AcpAgentSettings")
  const { agent, writeEnv, save } = useAgentPage()
  const settings = claudeSettings(agent)
  const change = useSettingsFile()
  // settings.json can't be changed while it can't be read.
  const locked = settings.error !== null

  const setFlag = (flag: ClaudeFlag, on: boolean) =>
    void save(change((now) => ({ env: claudeFlagChange(now, flag, on) })))
  const setCache = (key: PromptCacheKey, on: boolean) =>
    void save(change(() => ({ config: promptCacheChange(key, on) })))

  return (
    <>
      {settings.error ? <SettingsError>{settings.error}</SettingsError> : null}
      <SettingCard>
        <SafetyChecksSetting description={t("safetyChecks.claudeHint")} />
        <SwitchSetting
          title={t("claude.thinkingSummaries")}
          description={t("claude.thinkingSummariesHint")}
          checked={settings.thinkingSummaries}
          onChange={(on) =>
            void save(writeEnv(agent.agent_type, thinkingSummariesChange(on)))
          }
        />
        <SwitchSetting
          title={t("promptSuggestions")}
          description={t("promptSuggestionsHint")}
          checked={settings.promptSuggestions}
          disabled={locked}
          onChange={(on) =>
            void save(change(() => promptSuggestionsChange(on)))
          }
        />
        <SwitchSetting
          title={t("claude.promptCacheMain")}
          description={t("claude.promptCacheHint")}
          checked={settings.promptCache[PROMPT_CACHE_KEY]}
          disabled={locked}
          onChange={(on) => setCache(PROMPT_CACHE_KEY, on)}
        />
        <SwitchSetting
          title={t("claude.promptCacheSubagent")}
          checked={settings.promptCache[SUBAGENT_PROMPT_CACHE_KEY]}
          disabled={locked}
          onChange={(on) => setCache(SUBAGENT_PROMPT_CACHE_KEY, on)}
        />
        <SwitchSetting
          title={t("claude.sendAttributionHeader")}
          checked={settings.attributionHeader}
          disabled={locked}
          onChange={(on) => setFlag("attributionHeader", on)}
        />
        <SwitchSetting
          title={t("claude.disableNonessentialTraffic")}
          checked={settings.noNonessentialTraffic}
          disabled={locked}
          onChange={(on) => setFlag("noNonessentialTraffic", on)}
        />
        <SwitchSetting
          title={t("claude.gatewayDiscovery")}
          description={t("claude.gatewayDiscoveryHint")}
          checked={settings.gatewayDiscovery}
          disabled={locked}
          onChange={(on) => setFlag("gatewayDiscovery", on)}
        />
      </SettingCard>
      {locked ? null : <ClaudeOwnModels />}
    </>
  )
}

/** The models of Claude's own settings; a provider's are its connection's. */
function ClaudeOwnModels() {
  const { agent, write } = useAgentPage()
  const change = useSettingsFile()
  const { models, endpoint } = claudeSettings(agent)
  const picker = agent.claude_model_picker ?? []
  const form = useFormDraft<ClaudeProviderModel>(
    agent.agent_type,
    "own-models",
    { ...models, pickerModels: picker }
  )
  const state = useSaveState()
  // Asked the way Claude sends this key: as a Bearer token. Without an
  // endpoint of its own there is nothing to ask but Anthropic.
  const listed = useProviderModels(
    endpoint.baseUrl
      ? {
          protocol: "anthropic",
          baseUrl: endpoint.baseUrl,
          keyHeader: "bearer",
          ...ownKey(agent.agent_type, endpoint.token),
        }
      : null
  )

  const submit = () =>
    state.run(async () => {
      const { pickerModels = [], ...next } = form.value
      const patch = claudeModelsChange(agent, next)
      if (!sameModels(patch, claudeModelsChange(agent, models))) {
        await change((now) => ({ env: claudeModelsChange(now, next) }), false)
      }
      if (!sameModelIds(pickerModels, picker)) {
        await write(
          agent.agent_type,
          () => acpUpdateClaudeModelPicker(pickerModels),
          () => ({ claude_model_picker: pickerModels }),
          false
        )
      }
      form.saved(form.text)
    })

  return (
    <OwnModels>
      <ClaudeModelTable
        value={form.value}
        onChange={form.change}
        state={endpoint.baseUrl ? listed : null}
      />
      <SaveRow
        state={state}
        dirty={form.dirty}
        outdated={form.outdated}
        onSave={() => void submit()}
        onDiscard={form.discard}
      />
    </OwnModels>
  )
}

function sameModels(a: EnvPatch, b: EnvPatch): boolean {
  return JSON.stringify(a) === JSON.stringify(b)
}
