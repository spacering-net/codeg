"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"

import {
  ModelIdInputWithFetch,
  ModelIdListField,
} from "@/components/settings/provider-models"
import { SettingCard } from "@/components/shared/setting-card"
import { Input } from "@/components/ui/input"
import { Skeleton } from "@/components/ui/skeleton"
import { useProviderModels } from "@/hooks/use-provider-models"
import {
  acpUpdatePiConfig,
  listPiModelCapabilities,
  loadPiConfig,
  type PiModelCatalog,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { PI_BUILTIN_PROVIDERS } from "@/lib/pi-providers"
import {
  PI_THINKING_LEVELS,
  clampThinkingLevel,
  implicitWireValue,
  isPiThinkingLevel,
  supportedLevels,
  toggleLevel,
  type PiThinkingLevel,
} from "@/lib/pi-thinking"

import {
  PI_CUSTOM_API_PROTOCOLS,
  PI_FOLDERS,
  isRelativePiFolder,
  piDraftOf,
  piDraftWith,
  piDraftWithProvider,
  piModelsProtocol,
  piProblem,
  piStoredModels,
  piThinkingLevelOf,
  piUpdateOf,
  type PiConfig,
  type PiDraft,
} from "../pi"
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

/** The provider picker's entry for one of the user's own. */
const CUSTOM = "@custom"

export function PiWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent } = useAgentPage()
  const relative = isRelativePiFolder(agent.env[PI_FOLDERS.config] ?? "")
  const [config, setConfig] = useState<PiConfig | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    if (relative) return
    let stale = false
    loadPiConfig().then(
      (loaded) => {
        if (!stale) setConfig(loaded)
      },
      (reason) => {
        if (!stale) setError(toErrorMessage(reason))
      }
    )
    return () => {
      stale = true
    }
  }, [relative])

  if (config) return <PiForm config={config} onClose={onClose} />
  const problem = relative
    ? t("pi.relativeAgentDir")
    : error
      ? t("pi.configLoadFailed", { message: error })
      : null
  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      description={problem ?? t("pi.configDescription")}
      onClose={onClose}
    >
      {problem ? null : <Skeleton className="h-40 w-full" />}
    </WayDialog>
  )
}

function PiForm({ config, onClose }: WayProps & { config: PiConfig }) {
  const t = useTranslations("AcpAgentSettings")
  const tModels = useTranslations("ProviderModels")
  const { agent, write } = useAgentPage()
  const [form, setForm] = useState(() => piDraftOf(config))
  const set = (patch: Partial<PiDraft>) =>
    setForm(piDraftWith(config, form, patch))

  const provider = form.provider.trim()
  const hasKey = config.authProviders.includes(provider)
  const listed = useProviderModels(
    form.custom
      ? {
          protocol: piModelsProtocol(form.api),
          baseUrl: form.baseUrl,
          apiKey: form.apiKey,
          storedKey: hasKey ? { kind: "piAuth", provider } : null,
        }
      : null
  )

  const { reasoning } = form
  const problem = piProblem(form)
  const levels: readonly PiThinkingLevel[] = !form.custom
    ? PI_THINKING_LEVELS
    : reasoning.enabled
      ? reasoning.levels
      : ["off"]

  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      description={t("pi.configDescription")}
      form={form}
      problem={problem ? t(`pi.${problem}`) : null}
      onSave={() =>
        write(agent.agent_type, () => acpUpdatePiConfig(piUpdateOf(form)))
      }
      onClose={onClose}
    >
      <WaySelect
        label={t("ways.provider")}
        value={form.custom ? CUSTOM : form.provider}
        placeholder={t("pi.providerPlaceholder")}
        options={[
          { value: CUSTOM, label: t("pi.customProvider") },
          ...builtInProviders(form.custom ? "" : provider),
        ]}
        onChange={(value) =>
          setForm(
            piDraftWithProvider(config, form, value === CUSTOM ? null : value)
          )
        }
      />
      {form.custom ? (
        <>
          <WayText
            label={t("pi.providerIdLabel")}
            hint={t("pi.customProviderHint")}
            value={form.provider}
            onChange={(id) => set({ provider: id })}
            placeholder="my-provider"
          />
          <WaySelect
            label={t("pi.apiProtocolLabel")}
            value={form.api}
            options={PI_CUSTOM_API_PROTOCOLS.map((api) => ({
              value: api,
              label: api,
            }))}
            onChange={(api) => set({ api })}
          />
          <WayText
            label={t("ways.address")}
            value={form.baseUrl}
            onChange={(baseUrl) => set({ baseUrl })}
            placeholder="https://api.example.com/v1"
          />
        </>
      ) : null}
      <WaySecret
        label={t("ways.key")}
        hint={t("pi.apiKeyHint")}
        value={form.apiKey}
        stored=""
        onChange={(apiKey) => set({ apiKey })}
        placeholder={hasKey ? t("pi.apiKeySetPlaceholder") : "sk-..."}
      />
      <WayField label={t("pi.modelLabel")}>
        {(id) => (
          <ModelIdInputWithFetch
            id={id}
            value={form.model}
            onChange={(model) => set({ model })}
            state={form.custom ? listed : null}
            placeholder="claude-sonnet-5-6"
          />
        )}
      </WayField>
      {form.custom ? (
        <>
          <ModelIdListField
            ids={form.models ?? piStoredModels(config, provider)}
            onChange={(models) => set({ models })}
            state={listed}
            title={tModels("piList.title")}
            hint={tModels("piList.hint")}
          />
          <SettingCard>
            <SwitchSetting
              title={t("pi.reasoningTitle")}
              description={t("pi.reasoningDescription")}
              checked={reasoning.enabled}
              onChange={(enabled) =>
                set({
                  reasoning: {
                    ...reasoning,
                    enabled,
                    // Most providers refuse the two highest.
                    levels:
                      enabled && reasoning.levels.length === 0
                        ? PI_THINKING_LEVELS.filter(
                            (level) => level !== "xhigh" && level !== "max"
                          )
                        : reasoning.levels,
                  },
                })
              }
            />
          </SettingCard>
          {reasoning.enabled ? (
            <>
              <WayChips
                label={t("pi.levelsLabel")}
                hint={t("pi.levelsHint")}
                choices={PI_THINKING_LEVELS}
                picked={reasoning.levels}
                onToggle={(level) =>
                  set({
                    reasoning: {
                      ...reasoning,
                      levels: toggleLevel(
                        reasoning.levels,
                        level as PiThinkingLevel
                      ),
                    },
                  })
                }
              />
              {reasoning.levels.length > 0 ? (
                <details className="group/wire">
                  <summary className="cursor-pointer text-xs text-muted-foreground hover:text-foreground">
                    {t("pi.wireValuesTitle")}
                  </summary>
                  <div className="grid gap-2 pt-2">
                    {reasoning.levels.map((level) => (
                      <label
                        key={level}
                        className="flex items-center gap-2 font-mono text-xs text-muted-foreground"
                      >
                        <span className="w-16 shrink-0">{level}</span>
                        <Input
                          value={reasoning.wireValues[level] ?? ""}
                          onChange={(event) =>
                            set({
                              reasoning: {
                                ...reasoning,
                                wireValues: {
                                  ...reasoning.wireValues,
                                  [level]: event.target.value,
                                },
                              },
                            })
                          }
                          placeholder={implicitWireValue(level)}
                          spellCheck={false}
                          className="h-7 text-xs"
                        />
                      </label>
                    ))}
                    <p className="text-xs leading-5 text-muted-foreground">
                      {t("pi.wireValuesHint")}
                    </p>
                  </div>
                </details>
              ) : null}
            </>
          ) : null}
        </>
      ) : null}
      <WaySelect
        label={t("pi.thinkingLabel")}
        value={piThinkingLevelOf(form) || "off"}
        options={levels.map((level) => ({
          value: level,
          label: t(`pi.thinking.${level}`),
        }))}
        onChange={(thinkingLevel) => set({ thinkingLevel })}
      />
      {!form.custom && provider && form.model.trim() ? (
        <LevelsHint
          provider={provider}
          model={form.model.trim()}
          level={form.thinkingLevel}
        />
      ) : null}
    </WayDialog>
  )
}

/** Pi's own providers, with the one its file names when it isn't among them. */
function builtInProviders(picked: string) {
  const known = PI_BUILTIN_PROVIDERS.map(({ id, label }) => ({
    value: id,
    label,
  }))
  return !picked || known.some(({ value }) => value === picked)
    ? known
    : [...known, { value: picked, label: picked }]
}

/**
 * What Pi itself says about the thinking levels of one of its own models. The
 * level is one setting for all models, lowered for those that don't have it,
 * so this only tells: nothing is refused on it.
 */
function LevelsHint({
  provider,
  model,
  level,
}: {
  provider: string
  model: string
  level: string
}) {
  const t = useTranslations("AcpAgentSettings")
  const [catalog, setCatalog] = useState<PiModelCatalog | null>(null)
  useEffect(() => {
    let stale = false
    listPiModelCapabilities().then(
      (value) => {
        if (!stale) setCatalog(value)
      },
      () => {
        if (!stale) setCatalog({ status: "failed", models: [] })
      }
    )
    return () => {
      stale = true
    }
  }, [])
  if (!catalog) return null

  const name = (one: PiThinkingLevel) => t(`pi.thinking.${one}`)
  const found = catalog.models.find(
    (one) => one.provider === provider && one.id === model
  )
  const offered = found ? supportedLevels(found) : null
  const asked = isPiThinkingLevel(level) ? level : null
  const runs = asked && offered ? clampThinkingLevel(asked, offered) : null
  const text =
    catalog.status !== "ok"
      ? t("pi.catalogUnavailable")
      : !offered
        ? t("pi.modelNotListed")
        : asked && runs && runs !== asked
          ? t("pi.levelClamped", {
              model,
              level: name(asked),
              effective: name(runs),
            })
          : offered.some((one) => one !== "off")
            ? t("pi.modelLevels", {
                model,
                levels: offered.map(name).join(" · "),
              })
            : t("pi.modelNoThinking", { model })
  return <p className="text-xs leading-5 text-muted-foreground">{text}</p>
}
