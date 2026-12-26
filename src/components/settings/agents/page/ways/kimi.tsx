"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Plus } from "lucide-react"

import {
  ModelIdInputWithFetch,
  useProviderModelsErrorText,
} from "@/components/settings/provider-models"
import { SettingCard } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { useProviderModels } from "@/hooks/use-provider-models"
import { acpUpdateKimiCodeConfig } from "@/lib/api"

import {
  KIMI_DEFAULT_MAX_CONTEXT,
  KIMI_INTERFACE_TYPES,
  KIMI_MODEL_PLACEHOLDER,
  kimiBaseUrlOf,
  kimiConfigOf,
  kimiDraftFromConfig,
  kimiEffortChoices,
  kimiInterfaceMeta,
  kimiMaxContextForModel,
  kimiOverridingEnvKeys,
  kimiUpdateOf,
  toggleKimiEffort,
  validateKimiDraft,
  type KimiDraft,
  type KimiEndpointRegion,
  type KimiInterfaceType,
  type KimiNativeAuthType,
} from "../kimi"
import { ownKey } from "../own-key"
import { SwitchSetting } from "../setting-fields"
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

// A select's item can't hold an empty value: "Kimi's choice" goes by this one.
const EFFORT_AUTO = "@auto"

export function KimiWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, write } = useAgentPage()
  const config = kimiConfigOf(agent.config_json)
  const [form, setForm] = useState(() => kimiDraftFromConfig(config))
  // A window typed by hand stays when another model is picked.
  const [ownContext, setOwnContext] = useState(false)
  const set = (patch: Partial<KimiDraft>) => setForm({ ...form, ...patch })

  const meta = kimiInterfaceMeta(form.interfaceType)
  const listed = useProviderModels(
    meta.usesApiKey && meta.modelsProtocol
      ? {
          protocol: meta.modelsProtocol,
          baseUrl: kimiBaseUrlOf(form) || meta.sdkBaseUrl,
          ...ownKey(agent.agent_type, form.apiKey),
        }
      : null
  )
  const listError = useProviderModelsErrorText()
  const model = form.model.trim()
  // The key works, and doesn't reach the model that is about to be stored.
  const unlisted =
    model !== "" &&
    listed.models.length > 0 &&
    !listed.models.some(({ id }) => id === model)

  const [problem] = Object.values(validateKimiDraft(form))
  const overriding = kimiOverridingEnvKeys(agent.env)
  const store = (params: Parameters<typeof acpUpdateKimiCodeConfig>[0]) =>
    write(agent.agent_type, () => acpUpdateKimiCodeConfig(params))

  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      description={t("kimiCode.configDescription")}
      form={form}
      problem={problem ? t(`kimiCode.${problem}`) : null}
      onSave={() => store(kimiUpdateOf(form))}
      onRemove={
        config.hasManagedBlock ? () => store({ mode: "login" }) : undefined
      }
      onClose={onClose}
    >
      {overriding.length > 0 ? (
        <p className="text-xs leading-5 text-amber-600 dark:text-amber-400">
          {t("kimiCode.envOverrideWarning", { keys: overriding.join(", ") })}
        </p>
      ) : null}
      <WaySelect
        label={t("kimiCode.interfaceTypeLabel")}
        hint={t("kimiCode.interfaceTypeHint")}
        value={form.interfaceType}
        options={KIMI_INTERFACE_TYPES}
        onChange={(value) => {
          const interfaceType = value as KimiInterfaceType
          set(
            interfaceType === "kimi"
              ? { interfaceType, region: "international", baseUrl: "" }
              : {
                  interfaceType,
                  baseUrl: kimiInterfaceMeta(interfaceType).defaultBaseUrl,
                }
          )
        }}
      />
      {form.interfaceType === "kimi" ? (
        <WaySelect
          label={t("kimiCode.endpointLabel")}
          value={form.region}
          options={[
            {
              value: "international",
              label: t("kimiCode.regionInternational"),
            },
            { value: "china", label: t("kimiCode.regionChina") },
            { value: "custom", label: t("kimiCode.endpointCustom") },
          ]}
          onChange={(region) => set({ region: region as KimiEndpointRegion })}
        />
      ) : null}
      {form.interfaceType !== "kimi" || form.region === "custom" ? (
        <WayText
          label={t("ways.address")}
          hint={
            meta.requiresBaseUrl || form.interfaceType === "kimi"
              ? undefined
              : t("kimiCode.baseUrlHint")
          }
          value={form.baseUrl}
          onChange={(baseUrl) => set({ baseUrl })}
          placeholder="https://api.example.com/v1"
        />
      ) : null}
      {meta.usesApiKey ? (
        <>
          <WaySecret
            label={t("ways.key")}
            hint={t("kimiCode.apiKeyHint")}
            value={form.apiKey}
            stored={config.key ?? ""}
            onChange={(apiKey) => set({ apiKey })}
            placeholder="sk-..."
            clearable={false}
          />
          <WaySelect
            label={t("kimiCode.authTypeLabel")}
            hint={t("kimiCode.authTypeHint")}
            value={form.authType}
            options={[
              { value: "api_key", label: t("kimiCode.authTypeApiKey") },
              { value: "env", label: t("kimiCode.authTypeEnv") },
            ]}
            onChange={(authType) =>
              set({ authType: authType as KimiNativeAuthType })
            }
          />
        </>
      ) : (
        <>
          <WayText
            label={t("ways.project")}
            variable="GOOGLE_CLOUD_PROJECT"
            hint={t("kimiCode.vertexHint")}
            value={form.vertexProject}
            onChange={(vertexProject) => set({ vertexProject })}
            placeholder="my-gcp-project"
          />
          <WayText
            label={t("ways.location")}
            variable="GOOGLE_CLOUD_LOCATION"
            value={form.vertexLocation}
            onChange={(vertexLocation) => set({ vertexLocation })}
            placeholder="us-central1"
          />
        </>
      )}
      <WayField
        label={t("kimiCode.modelLabel")}
        hint={
          listed.error
            ? `${t("kimiCode.fetchModelsFailed")}: ${listError(listed.error)}`
            : unlisted
              ? t("kimiCode.modelNotInList")
              : listed.list
                ? listed.models.length > 0
                  ? t("kimiCode.fetchModelsOk", {
                      count: listed.models.length,
                    })
                  : t("kimiCode.fetchModelsEmpty")
                : t("kimiCode.modelHint")
        }
      >
        {(id) => (
          <ModelIdInputWithFetch
            id={id}
            value={form.model}
            onChange={(next) => {
              const context =
                kimiMaxContextForModel(next) ??
                listed.models.find((one) => one.id === next.trim())
                  ?.contextWindow
              set({
                model: next,
                ...(context && !ownContext
                  ? { maxContext: String(context) }
                  : {}),
              })
            }}
            state={listed}
            placeholder={KIMI_MODEL_PLACEHOLDER}
          />
        )}
      </WayField>
      <WayText
        label={t("kimiCode.maxContextLabel")}
        hint={t("kimiCode.maxContextHint")}
        value={form.maxContext}
        onChange={(maxContext) => {
          setOwnContext(true)
          set({ maxContext })
        }}
        placeholder={String(KIMI_DEFAULT_MAX_CONTEXT)}
      />
      <SettingCard>
        <SwitchSetting
          title={t("kimiCode.reasoningTitle")}
          description={t("kimiCode.reasoningDescription")}
          checked={form.reasoningEnabled}
          onChange={(reasoningEnabled) => set({ reasoningEnabled })}
        />
        {form.reasoningEnabled ? (
          <SwitchSetting
            title={t("kimiCode.alwaysThinkingLabel")}
            checked={form.alwaysThinking}
            onChange={(alwaysThinking) => set({ alwaysThinking })}
          />
        ) : null}
      </SettingCard>
      {form.reasoningEnabled ? (
        <>
          <WayChips
            label={t("kimiCode.effortsLabel")}
            hint={
              form.supportEfforts.length === 0
                ? t("kimiCode.effortsEmptyHint")
                : t("kimiCode.effortsHint")
            }
            choices={kimiEffortChoices(form.supportEfforts)}
            picked={form.supportEfforts}
            onToggle={(effort) => set(toggleKimiEffort(form, effort))}
          />
          <OtherEffort
            onAdd={(effort) => {
              if (form.supportEfforts.includes(effort)) return
              set(toggleKimiEffort(form, effort))
            }}
          />
          {form.supportEfforts.length > 0 ? (
            <WaySelect
              label={t("kimiCode.defaultEffortLabel")}
              value={form.defaultEffort || EFFORT_AUTO}
              options={[
                { value: EFFORT_AUTO, label: t("kimiCode.defaultEffortAuto") },
                ...form.supportEfforts.map((effort) => ({
                  value: effort,
                  label: effort,
                })),
              ]}
              onChange={(effort) =>
                set({ defaultEffort: effort === EFFORT_AUTO ? "" : effort })
              }
            />
          ) : null}
        </>
      ) : null}
    </WayDialog>
  )
}

/** A level the common ones don't have: Kimi sends any to the provider. */
function OtherEffort({ onAdd }: { onAdd: (effort: string) => void }) {
  const t = useTranslations("AcpAgentSettings")
  const ime = useImeGuard()
  const [text, setText] = useState("")
  const add = () => {
    const effort = text.trim()
    if (!effort) return
    onAdd(effort)
    setText("")
  }
  return (
    <div className="flex items-center gap-2">
      <Input
        value={text}
        aria-label={t("kimiCode.effortsCustomPlaceholder")}
        placeholder={t("kimiCode.effortsCustomPlaceholder")}
        onChange={(event) => setText(event.target.value)}
        {...ime.props}
        onKeyDown={(event) => {
          if (ime.isComposing(event) || event.key !== "Enter") return
          event.preventDefault()
          add()
        }}
      />
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={!text.trim()}
        onClick={add}
      >
        <Plus className="size-3.5" aria-hidden="true" />
        {t("kimiCode.effortsAdd")}
      </Button>
    </div>
  )
}
