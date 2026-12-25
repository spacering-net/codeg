"use client"

import { useCallback, useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { Eye, EyeOff, FolderCog, KeyRound, Loader2, Save } from "lucide-react"
import { toast } from "sonner"

import {
  AgentPanelCard,
  AgentPanelGroup,
  AgentPanelSaveBar,
} from "@/components/settings/agent-panel-layout"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import {
  acpUpdatePiConfig,
  loadPiConfig,
  listPiModelCapabilities,
  type PiModelCatalog,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { useProviderModels } from "@/hooks/use-provider-models"
import {
  ModelIdInputWithFetch,
  ModelIdListField,
} from "@/components/settings/provider-models"
import type { ProviderModelsProtocol } from "@/lib/types"
import { PI_CONFIG_DIR_ENV } from "@/lib/pi-config"
import { PI_BUILTIN_PROVIDERS } from "@/lib/pi-providers"
import {
  PI_THINKING_LEVELS,
  clampThinkingLevel,
  implicitWireValue,
  isPiThinkingLevel,
  reasoningFromModel,
  reasoningToMap,
  supportedLevels,
  toggleLevel,
  type PiModelReasoning,
  type PiThinkingLevel,
} from "@/lib/pi-thinking"
import type { AcpAgentInfo } from "@/lib/types"
import { cn } from "@/lib/utils"

const PI_SESSION_DIR_ENV = "PI_CODING_AGENT_SESSION_DIR"
/**
 * LEGACY per-agent `env_json` flag that used to gate launch-time workspace-trust
 * seeding. codeg no longer seeds pi's `trust.json` — auto-trusting the opened
 * folder let a repo's own `.pi/extensions` execute at pi startup — so nothing
 * reads this key any more. It stays reserved so a `"0"` persisted by an older
 * build keeps out of the raw env editor instead of resurfacing there as a
 * user-defined variable.
 */
const PI_TRUST_WORKSPACE_ENV = "PI_ACP_TRUST_WORKSPACE"

/**
 * Reserved env keys the structured pi UI owns: `PI_CODING_AGENT_DIR` and
 * `PI_CODING_AGENT_SESSION_DIR`, which pi reads itself, and the inert legacy
 * key above. They persist through the same per-agent `env_json` path every
 * other env var uses, so the structured UI needs no bespoke storage.
 */
export const PI_RESERVED_ENV_KEYS = [
  PI_CONFIG_DIR_ENV,
  PI_SESSION_DIR_ENV,
  PI_TRUST_WORKSPACE_ENV,
] as const

/** A custom provider as `loadPiConfig` projects it out of `models.json`. */
type PiCustomProvider = Awaited<
  ReturnType<typeof loadPiConfig>
>["customProviders"][number]

/** A model that has never declared reasoning — pi treats it as `["off"]` only. */
const NO_REASONING: PiModelReasoning = {
  enabled: false,
  levels: [],
  wireValues: {},
}

/** Sentinel Select value that switches the credentials form to custom mode. */
const PI_CUSTOM_SENTINEL = "__custom__"

/** Wire protocols pi accepts for a custom provider in `models.json`. */
const PI_CUSTOM_API_PROTOCOLS = [
  "openai-completions",
  "openai-responses",
  "anthropic-messages",
  "google-generative-ai",
]

/** How a custom provider speaking `api` lists its models. */
function piModelsProtocol(api: string): ProviderModelsProtocol {
  if (api === "anthropic-messages") return "anthropic"
  if (api === "google-generative-ai") return "gemini"
  return "openai"
}

function isAbsolutePiPath(path: string): boolean {
  return (
    path.startsWith("/") ||
    path.startsWith("\\\\") ||
    /^[A-Za-z]:[\\/]/.test(path)
  )
}

function hasRelativePiAgentDir(dir: string): boolean {
  const value = dir.trim()
  return (
    value !== "" &&
    value !== "~" &&
    !value.startsWith("~/") &&
    !value.startsWith("~\\") &&
    !isAbsolutePiPath(value)
  )
}

/**
 * Build the env map to persist for pi's directories: each override is written
 * when set and removed when empty, which puts pi back on its own default.
 * Unrelated env keys are preserved untouched, so this never clobbers other
 * per-agent env.
 */
export function buildPiRuntimeEnv(
  prevEnv: Record<string, string>,
  configDir: string,
  sessionDir: string
): Record<string, string> {
  const env: Record<string, string> = { ...prevEnv }
  const cfg = configDir.trim()
  if (cfg) env[PI_CONFIG_DIR_ENV] = cfg
  else delete env[PI_CONFIG_DIR_ENV]
  const ses = sessionDir.trim()
  if (ses) env[PI_SESSION_DIR_ENV] = ses
  else delete env[PI_SESSION_DIR_ENV]
  return env
}

/**
 * What pi itself says about the selected built-in model's thinking levels.
 * Advisory only, and worded from the catalog's status: "pi does not list this
 * model" is only said when pi actually answered.
 */
function PiModelLevelsHint({
  model,
  catalog,
  levels,
  requested,
  clamped,
}: {
  model: string
  catalog: PiModelCatalog | null
  levels: readonly PiThinkingLevel[] | null
  requested: PiThinkingLevel | null
  clamped: PiThinkingLevel | null
}) {
  const t = useTranslations("AcpAgentSettings")
  const label = (level: PiThinkingLevel) => t(`pi.thinking.${level}`)
  // Still asking — or a relative agent dir, whose own error is shown above.
  if (!catalog || catalog.status === "relative_path") return null
  if (catalog.status !== "ok") {
    return (
      <p className="text-2xs text-muted-foreground">
        {t("pi.catalogUnavailable")}
      </p>
    )
  }
  if (!levels) {
    return (
      <p className="text-2xs text-muted-foreground">{t("pi.modelNotListed")}</p>
    )
  }
  if (requested && clamped && clamped !== requested) {
    return (
      <p className="text-2xs text-amber-600 dark:text-amber-400">
        {t("pi.levelClamped", {
          model,
          level: label(requested),
          effective: label(clamped),
        })}
      </p>
    )
  }
  const thinks = levels.some((level) => level !== "off")
  return (
    <p className="text-2xs text-muted-foreground">
      {thinks
        ? t("pi.modelLevels", {
            model,
            levels: levels.map(label).join(" · "),
          })
        : t("pi.modelNoThinking", { model })}
    </p>
  )
}

/**
 * Dedicated settings panel for pi. Two concerns, two stores:
 *  - Credentials/model — written to pi's native `~/.pi/agent/settings.json`
 *    (`defaultProvider`/`defaultModel`/`defaultThinkingLevel`) and `auth.json`
 *    (the API key) via the `acp_update_pi_config` backend.
 *  - Directories — optional config/session dir overrides, saved to the
 *    per-agent `env_json`. Which pi runs is not set here: installing it and
 *    choosing your own copy are the agent page's.
 */
export function PiConfigPanel({
  agent,
  saving,
  onSaveEnv,
  onSaved,
}: {
  agent: AcpAgentInfo
  saving: boolean
  onSaveEnv: (env: Record<string, string>, enabled: boolean) => Promise<unknown>
  onSaved: () => Promise<void>
}) {
  const t = useTranslations("AcpAgentSettings")
  const tModels = useTranslations("ProviderModels")

  // --- Credentials (pi's native ~/.pi/agent/{settings,auth,models}.json) ---
  // `selectedProvider` is the Select value: a built-in id, a loaded-but-not-
  // enumerated built-in, or PI_CUSTOM_SENTINEL. In custom mode the effective
  // provider is `customId` (the key written to models.json / auth.json).
  const [selectedProvider, setSelectedProvider] = useState("")
  const [customId, setCustomId] = useState("")
  const [customBaseUrl, setCustomBaseUrl] = useState("")
  const [customApi, setCustomApi] = useState(PI_CUSTOM_API_PROTOCOLS[0])
  const [customProviders, setCustomProviders] = useState<PiCustomProvider[]>([])
  /** The custom provider's model list as edited; `null` until touched, so a
   *  save leaves the list on disk as it is. */
  const [customModels, setCustomModels] = useState<string[] | null>(null)
  const [model, setModel] = useState("")
  const [thinkingLevel, setThinkingLevel] = useState("")
  const [apiKey, setApiKey] = useState("")
  const [showKey, setShowKey] = useState(false)
  const [authProviders, setAuthProviders] = useState<string[]>([])
  const [savingCreds, setSavingCreds] = useState(false)
  const [loadingCreds, setLoadingCreds] = useState(true)
  const [reasoning, setReasoning] = useState<PiModelReasoning>(NO_REASONING)
  const [showWireValues, setShowWireValues] = useState(false)
  const [configLoadError, setConfigLoadError] = useState<string | null>(null)
  // pi's own model catalog, tagged with the runtime it came from (see
  // `catalogSource` below). Only ever a hint source — nothing is refused on it.
  const [catalog, setCatalog] = useState<{
    source: string
    value: PiModelCatalog
  } | null>(null)
  // Bumped whenever pi's answer may have changed although neither its version
  // nor its agent dir did: a new API key (pi lists only providers it can
  // authenticate), re-saved directories.
  const [catalogRevision, setCatalogRevision] = useState(0)
  const savedAgentDir = agent.env?.[PI_CONFIG_DIR_ENV] ?? ""
  const invalidSavedAgentDir = hasRelativePiAgentDir(savedAgentDir)
  // Which runtime a catalog describes. A catalog from another runtime is not
  // shown at all; one from this runtime stays up while a newer answer loads.
  const catalogSource = `${agent.installed_version ?? ""}\n${savedAgentDir}`

  const isCustom = selectedProvider === PI_CUSTOM_SENTINEL
  const effectiveProvider = (isCustom ? customId : selectedProvider).trim()

  // The edited model list belongs to one provider; another one starts from
  // its own list on disk.
  const [customModelsFor, setCustomModelsFor] = useState(effectiveProvider)
  if (customModelsFor !== effectiveProvider) {
    setCustomModelsFor(effectiveProvider)
    setCustomModels(null)
  }
  const storedCustomModels =
    customProviders
      .find((provider) => provider.id === effectiveProvider)
      ?.models?.map((entry) => entry.id) ?? []
  // The custom provider's own models, asked the way its protocol lists them —
  // with the key typed here, else the one pi keeps for it.
  const providerModels = useProviderModels(
    isCustom
      ? {
          protocol: piModelsProtocol(customApi),
          baseUrl: customBaseUrl,
          apiKey,
          storedKey:
            effectiveProvider && authProviders.includes(effectiveProvider)
              ? { kind: "piAuth", provider: effectiveProvider }
              : null,
        }
      : null
  )

  // Rehydrate the reasoning controls whenever the edited model's identity changes
  // (provider switch, or a different model id typed in). Reading the stored entry
  // rather than defaulting the form to "off" is what stops a save from wiping a
  // declaration the user hand-wrote into models.json. Adjusting during render is
  // React's documented pattern for "reset state when the thing it describes
  // changes" — an effect would render one frame of the previous model's chips.
  // Newline separator: neither a provider key nor a model id can contain one,
  // so the halves cannot run together into a colliding key.
  const reasoningKey =
    loadingCreds || !isCustom ? null : `${effectiveProvider}\n${model.trim()}`
  const [lastReasoningKey, setLastReasoningKey] = useState<string | null>(null)
  if (reasoningKey !== null && reasoningKey !== lastReasoningKey) {
    setLastReasoningKey(reasoningKey)
    const stored = customProviders
      .find((provider) => provider.id === effectiveProvider)
      ?.models?.find((entry) => entry.id === model.trim())
    setReasoning(
      reasoningFromModel(stored?.reasoning, stored?.thinkingLevelMap)
    )
  }

  // The form mirrors pi's native files in the agent dir, so it reloads when —
  // and only when — that dir changes. Anything else (pi's version, the
  // sessions dir, a save) leaves the files where they are, and reloading then
  // would throw away edits the user has not saved yet.
  useEffect(() => {
    let cancelled = false
    // eslint-disable-next-line react-hooks/set-state-in-effect -- reload of pi's config files when the agent dir changes
    setLoadingCreds(true)
    setConfigLoadError(null)
    if (invalidSavedAgentDir) {
      setSelectedProvider("")
      setModel("")
      setThinkingLevel("")
      setAuthProviders([])
      setCustomProviders([])
      setLoadingCreds(false)
      return
    }
    loadPiConfig()
      .then((cfg) => {
        if (cancelled) return
        setModel(cfg.defaultModel ?? "")
        setThinkingLevel(cfg.defaultThinkingLevel ?? "")
        setAuthProviders(cfg.authProviders ?? [])
        const customs = cfg.customProviders ?? []
        setCustomProviders(customs)
        const dp = cfg.defaultProvider ?? ""
        const matched = customs.find((c) => c.id === dp)
        if (matched) {
          // defaultProvider is a custom/self-hosted provider → custom mode.
          setSelectedProvider(PI_CUSTOM_SENTINEL)
          setCustomId(matched.id)
          setCustomBaseUrl(matched.baseUrl)
          setCustomApi(matched.api || PI_CUSTOM_API_PROTOCOLS[0])
        } else {
          setSelectedProvider(dp)
        }
      })
      .catch((error) => {
        console.error("[Pi] load config failed", error)
        if (cancelled) return
        // Nothing the form still shows belongs to this agent dir; a save from
        // it would write another profile's provider and model here.
        setSelectedProvider("")
        setModel("")
        setThinkingLevel("")
        setAuthProviders([])
        setCustomProviders([])
        setConfigLoadError(toErrorMessage(error))
      })
      .finally(() => {
        if (!cancelled) setLoadingCreds(false)
      })
    return () => {
      cancelled = true
    }
  }, [savedAgentDir, invalidSavedAgentDir])

  useEffect(() => {
    let cancelled = false
    if (invalidSavedAgentDir) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- the no-fetch branch of the catalog load below
      setCatalog({
        source: catalogSource,
        value: { status: "relative_path", models: [] },
      })
      return
    }
    listPiModelCapabilities()
      .then((value) => {
        if (!cancelled) setCatalog({ source: catalogSource, value })
      })
      .catch((error) => {
        console.error("[Pi] list model catalog failed", error)
        if (!cancelled) {
          setCatalog({
            source: catalogSource,
            value: { status: "failed", models: [] },
          })
        }
      })
    return () => {
      cancelled = true
    }
  }, [catalogSource, catalogRevision, invalidSavedAgentDir])

  const currentCatalog =
    catalog?.source === catalogSource ? catalog.value : null
  const trimmedModel = model.trim()
  // What pi says about the selected built-in model, derived at render time so a
  // late answer can never attach one model's levels to another.
  const catalogModel =
    !isCustom && currentCatalog?.status === "ok"
      ? currentCatalog.models.find(
          (entry) =>
            entry.provider === effectiveProvider && entry.id === trimmedModel
        )
      : undefined
  const catalogLevels = catalogModel ? supportedLevels(catalogModel) : null
  // `defaultThinkingLevel` is ONE global preference: pi re-applies it, clamped,
  // each time it selects a model. So a built-in model lacking the level is
  // told, not refused — refusing would force the user to lower the level every
  // other model gets too. A custom provider declares its levels in this very
  // form, where a level outside them is a contradiction to fix before saving.
  const availableLevels: readonly PiThinkingLevel[] = isCustom
    ? reasoning.enabled
      ? reasoning.levels
      : ["off"]
    : PI_THINKING_LEVELS
  const defaultLevelUnlisted =
    isCustom &&
    reasoning.enabled &&
    thinkingLevel !== "" &&
    !reasoning.levels.includes(thinkingLevel as PiThinkingLevel)
  const requestedLevel = isPiThinkingLevel(thinkingLevel) ? thinkingLevel : null
  const clampedLevel =
    requestedLevel && catalogLevels
      ? clampThinkingLevel(requestedLevel, catalogLevels)
      : null
  const effectiveThinkingLevel =
    isCustom && !reasoning.enabled ? "off" : thinkingLevel

  const handleSaveCreds = useCallback(async () => {
    if (invalidSavedAgentDir) {
      toast.error(t("pi.relativeAgentDir"))
      return
    }
    const trimmedModel = model.trim()
    if (!effectiveProvider || !trimmedModel) {
      toast.error(t("pi.providerModelRequired"))
      return
    }
    const trimmedBaseUrl = customBaseUrl.trim()
    if (isCustom && !trimmedBaseUrl) {
      toast.error(t("pi.baseUrlRequired"))
      return
    }
    // An enabled declaration with nothing checked leaves pi with an empty
    // vocabulary, which clamps to `off` — the exact failure the card exists to
    // prevent, so refuse it rather than write it.
    if (isCustom && reasoning.enabled && reasoning.levels.length === 0) {
      toast.error(t("pi.levelsEmptyError"))
      return
    }
    if (defaultLevelUnlisted) {
      toast.error(t("pi.defaultLevelUnlisted"))
      return
    }
    const thinkingLevelMap = reasoningToMap(reasoning)
    setSavingCreds(true)
    try {
      await acpUpdatePiConfig({
        provider: effectiveProvider,
        model: trimmedModel,
        thinkingLevel: effectiveThinkingLevel || undefined,
        apiKey: apiKey.trim() || undefined,
        customBaseUrl: isCustom ? trimmedBaseUrl : undefined,
        customApi: isCustom ? customApi : undefined,
        modelReasoning: isCustom
          ? {
              reasoning: reasoning.enabled,
              thinkingLevelMap: thinkingLevelMap as Record<
                string,
                string | null
              >,
            }
          : undefined,
        customModels:
          isCustom && customModels !== null ? customModels : undefined,
      })
      if (apiKey.trim()) {
        setApiKey("")
        setAuthProviders((prev) =>
          prev.includes(effectiveProvider)
            ? prev
            : [...prev, effectiveProvider].sort()
        )
      }
      if (isCustom) {
        // Reflect the just-saved custom provider so a reopen rehydrates it —
        // including the model's declaration, so switching away and back shows
        // the chips that are now on disk rather than a stale read.
        setCustomProviders((prev) => {
          const previous = prev.find((c) => c.id === effectiveProvider)
          const listed = customModels === null ? null : new Set(customModels)
          const models = (previous?.models ?? []).filter(
            (entry) =>
              entry.id !== trimmedModel && (!listed || listed.has(entry.id))
          )
          for (const id of customModels ?? []) {
            if (id !== trimmedModel && !models.some((m) => m.id === id)) {
              models.push({ id, reasoning: null, thinkingLevelMap: {} })
            }
          }
          models.push({
            id: trimmedModel,
            reasoning: reasoning.enabled,
            thinkingLevelMap: thinkingLevelMap as Record<string, string | null>,
          })
          models.sort((a, b) => a.id.localeCompare(b.id))
          const next = prev.filter((c) => c.id !== effectiveProvider)
          next.push({
            id: effectiveProvider,
            baseUrl: trimmedBaseUrl,
            api: customApi,
            models,
          })
          next.sort((a, b) => a.id.localeCompare(b.id))
          return next
        })
      }
      await onSaved()
      // pi lists only providers it has credentials for, so a new key can add
      // the model this form is about.
      setCatalogRevision((previous) => previous + 1)
      toast.success(t("toasts.piSaved"))
    } catch (error) {
      console.error("[Pi] save config failed", error)
      toast.error(t("toasts.savePiFailed"))
    } finally {
      setSavingCreds(false)
    }
  }, [
    invalidSavedAgentDir,
    effectiveProvider,
    isCustom,
    customBaseUrl,
    customApi,
    model,
    effectiveThinkingLevel,
    defaultLevelUnlisted,
    reasoning,
    apiKey,
    customModels,
    onSaved,
    t,
  ])

  const providerHasKey =
    effectiveProvider !== "" && authProviders.includes(effectiveProvider)

  // Built-in enum, plus a loaded built-in that isn't in the curated list (so a
  // pre-existing defaultProvider is never dropped from the dropdown). An unknown
  // id doubles as its own label since we have no friendly name for it.
  const providerOptions =
    selectedProvider &&
    selectedProvider !== PI_CUSTOM_SENTINEL &&
    !PI_BUILTIN_PROVIDERS.some((p) => p.id === selectedProvider)
      ? [
          ...PI_BUILTIN_PROVIDERS,
          { id: selectedProvider, label: selectedProvider },
        ]
      : PI_BUILTIN_PROVIDERS

  const credsIncomplete =
    !effectiveProvider || !model.trim() || (isCustom && !customBaseUrl.trim())

  const handleProviderChange = useCallback(
    (value: string) => {
      setSelectedProvider(value)
      // Switching to custom with nothing typed yet → prefill from an existing
      // custom provider (if any) so a known endpoint need not be re-entered.
      if (
        value === PI_CUSTOM_SENTINEL &&
        !customId.trim() &&
        customProviders[0]
      ) {
        const first = customProviders[0]
        setCustomId(first.id)
        setCustomBaseUrl(first.baseUrl)
        setCustomApi(first.api || PI_CUSTOM_API_PROTOCOLS[0])
      }
    },
    [customId, customProviders]
  )

  // --- Directories (persisted to env_json reserved keys) ---
  const [configDir, setConfigDir] = useState(
    () => agent.env[PI_CONFIG_DIR_ENV] ?? ""
  )
  const [sessionDir, setSessionDir] = useState(
    () => agent.env[PI_SESSION_DIR_ENV] ?? ""
  )
  const invalidEnteredAgentDir = hasRelativePiAgentDir(configDir)

  const handleSaveRuntime = useCallback(async () => {
    if (invalidEnteredAgentDir) return
    const env = buildPiRuntimeEnv(agent.env, configDir, sessionDir)
    try {
      await onSaveEnv(env, agent.enabled)
      // A changed agent dir re-asks pi by itself (the catalog follows the saved
      // env); an unchanged one may still hold files edited since.
      if (env[PI_CONFIG_DIR_ENV] === agent.env[PI_CONFIG_DIR_ENV]) {
        setCatalogRevision((previous) => previous + 1)
      }
      toast.success(t("toasts.piRuntimeSaved"))
    } catch (error) {
      console.error("[Pi] save runtime failed", error)
      toast.error(t("toasts.savePiRuntimeFailed"))
    }
  }, [
    agent.env,
    agent.enabled,
    invalidEnteredAgentDir,
    configDir,
    sessionDir,
    onSaveEnv,
    t,
  ])

  return (
    <div className="space-y-4">
      {/* Directories — where pi keeps its config and its sessions. */}
      <AgentPanelGroup
        title={
          <>
            <FolderCog
              className="size-3.5 shrink-0 text-muted-foreground"
              aria-hidden="true"
            />
            {t("pi.runtimeTitle")}
          </>
        }
        description={t("pi.runtimeDescription")}
      >
        <AgentPanelCard>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.configDirLabel")}
            </label>
            <Input
              value={configDir}
              onChange={(event) => setConfigDir(event.target.value)}
              placeholder="~/.pi/agent"
              spellCheck={false}
            />
            {invalidEnteredAgentDir && (
              <p className="text-2xs text-destructive">
                {t("pi.relativeAgentDir")}
              </p>
            )}
            {configDir.trim() !== "" && (
              <p className="text-2xs text-amber-600 dark:text-amber-400">
                {t("pi.configDirSkillsNote")}
              </p>
            )}
          </div>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.sessionDirLabel")}
            </label>
            <Input
              value={sessionDir}
              onChange={(event) => setSessionDir(event.target.value)}
              placeholder="~/.pi/agent/sessions"
              spellCheck={false}
            />
          </div>
          {/*
          Both dirs persist to the per-agent `env_json`, which is injected
          into the spawned pi child and nowhere else — while the history
          parser resolves pi's sessions directory from codeg's OWN process
          environment. So a custom dir here splits the two: pi writes and
          resumes fine, and the sessions never show up in the list. Saying
          so beats letting the user discover it as missing history.
        */}
          {(configDir.trim() !== "" || sessionDir.trim() !== "") && (
            <p className="text-2xs text-amber-600 dark:text-amber-400">
              {t("pi.dirHistoryNote")}
            </p>
          )}
        </AgentPanelCard>

        <AgentPanelSaveBar>
          <Button
            type="button"
            size="sm"
            onClick={handleSaveRuntime}
            disabled={saving || invalidEnteredAgentDir}
            className="gap-1.5"
          >
            {saving ? (
              <>
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                {t("actions.saving")}
              </>
            ) : (
              <>
                <Save className="h-3.5 w-3.5" />
                {t("pi.saveRuntime")}
              </>
            )}
          </Button>
        </AgentPanelSaveBar>
      </AgentPanelGroup>

      {/* Credentials / model — pi's native settings.json / auth.json */}
      <AgentPanelGroup
        title={
          <>
            <KeyRound
              className="size-3.5 shrink-0 text-muted-foreground"
              aria-hidden="true"
            />
            {t("pi.configManagement")}
          </>
        }
        description={t("pi.configDescription")}
      >
        {invalidSavedAgentDir && (
          <p className="text-2xs text-destructive">
            {t("pi.relativeAgentDir")}
          </p>
        )}
        {configLoadError && (
          <p className="text-2xs text-destructive">
            {t("pi.configLoadFailed", { message: configLoadError })}
          </p>
        )}

        <AgentPanelCard>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.providerLabel")}
            </label>
            <Select
              value={selectedProvider}
              onValueChange={handleProviderChange}
              disabled={savingCreds || loadingCreds}
            >
              <SelectTrigger className="w-full">
                <SelectValue placeholder={t("pi.providerPlaceholder")} />
              </SelectTrigger>
              <SelectContent align="start">
                <SelectItem value={PI_CUSTOM_SENTINEL}>
                  {t("pi.customProvider")}
                </SelectItem>
                <SelectSeparator />
                {providerOptions.map((p) => (
                  <SelectItem key={p.id} value={p.id}>
                    {p.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>

          {isCustom && (
            <div className="space-y-2 border-t pt-3">
              <div className="grid grid-cols-2 gap-2">
                <div className="space-y-1.5">
                  <label className="text-2xs text-muted-foreground">
                    {t("pi.providerIdLabel")}
                  </label>
                  <Input
                    value={customId}
                    onChange={(event) => setCustomId(event.target.value)}
                    placeholder="my-provider"
                    spellCheck={false}
                    disabled={savingCreds || loadingCreds}
                  />
                </div>
                <div className="space-y-1.5">
                  <label className="text-2xs text-muted-foreground">
                    {t("pi.apiProtocolLabel")}
                  </label>
                  <Select
                    value={customApi}
                    onValueChange={setCustomApi}
                    disabled={savingCreds || loadingCreds}
                  >
                    <SelectTrigger className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent align="start">
                      {PI_CUSTOM_API_PROTOCOLS.map((api) => (
                        <SelectItem key={api} value={api}>
                          {api}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
              </div>
              <div className="space-y-1.5">
                <label className="text-2xs text-muted-foreground">
                  {t("pi.baseUrlLabel")}
                </label>
                <Input
                  value={customBaseUrl}
                  onChange={(event) => setCustomBaseUrl(event.target.value)}
                  placeholder="https://api.example.com/v1"
                  spellCheck={false}
                  disabled={savingCreds || loadingCreds}
                />
              </div>
              <p className="text-2xs text-muted-foreground">
                {t("pi.customProviderHint")}
              </p>
            </div>
          )}
        </AgentPanelCard>

        <AgentPanelCard>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.modelLabel")}
            </label>
            <ModelIdInputWithFetch
              value={model}
              onChange={setModel}
              state={providerModels}
              placeholder="claude-sonnet-5-6"
              disabled={savingCreds || loadingCreds}
            />
          </div>

          {isCustom && (
            <ModelIdListField
              ids={customModels ?? storedCustomModels}
              onChange={setCustomModels}
              state={providerModels}
              readOnly={savingCreds || loadingCreds}
              title={tModels("piList.title")}
              hint={tModels("piList.hint")}
            />
          )}
        </AgentPanelCard>

        {/* ---- Reasoning card ----
            pi reads `reasoning: modelDef.reasoning ?? false`, and an undeclared
            model gets `["off"]` as its whole thinking vocabulary — so every level
            the composer sends is clamped back and the picker snaps to Off. Only
            custom providers need this: a built-in model carries pi's own, more
            accurate declaration. */}
        {isCustom && (
          <AgentPanelCard
            title={t("pi.reasoningTitle")}
            description={t("pi.reasoningDescription")}
            control={
              <label className="flex cursor-pointer items-center gap-1.5 text-2xs text-muted-foreground">
                <Switch
                  checked={reasoning.enabled}
                  onCheckedChange={(checked) =>
                    setReasoning((prev) => ({
                      ...prev,
                      enabled: checked,
                      // First enable with nothing remembered → offer pi's whole
                      // vocabulary bar xhigh, which most backends reject.
                      levels:
                        checked && prev.levels.length === 0
                          ? PI_THINKING_LEVELS.filter(
                              (level) => level !== "xhigh" && level !== "max"
                            )
                          : prev.levels,
                    }))
                  }
                  disabled={savingCreds || loadingCreds}
                  aria-label={t("pi.reasoningEnableLabel")}
                />
                {t("pi.reasoningEnableLabel")}
              </label>
            }
          >
            {reasoning.enabled && (
              <>
                <div className="space-y-1">
                  <label className="text-2xs text-muted-foreground">
                    {t("pi.levelsLabel")}
                  </label>
                  <div className="flex flex-wrap gap-1.5">
                    {PI_THINKING_LEVELS.map((level) => {
                      const active = reasoning.levels.includes(level)
                      return (
                        <button
                          key={level}
                          type="button"
                          disabled={savingCreds || loadingCreds}
                          onClick={() =>
                            setReasoning((prev) => ({
                              ...prev,
                              levels: toggleLevel(prev.levels, level),
                            }))
                          }
                          aria-pressed={active}
                          className={cn(
                            "rounded-4xl border px-2 py-0.5 font-mono text-2xs transition-colors",
                            active
                              ? "border-primary/40 bg-primary/10 text-foreground"
                              : "border-border text-muted-foreground hover:bg-muted"
                          )}
                        >
                          {level}
                        </button>
                      )
                    })}
                  </div>
                  <p className="text-2xs text-muted-foreground">
                    {reasoning.levels.length === 0
                      ? t("pi.levelsEmptyError")
                      : t("pi.levelsHint")}
                  </p>
                </div>

                {reasoning.levels.length > 0 && (
                  <div className="space-y-1">
                    <button
                      type="button"
                      onClick={() => setShowWireValues((prev) => !prev)}
                      className="text-2xs text-muted-foreground hover:text-foreground"
                    >
                      {showWireValues ? "▾ " : "▸ "}
                      {t("pi.wireValuesTitle")}
                    </button>
                    {showWireValues && (
                      <div className="space-y-2 border-t pt-3">
                        {reasoning.levels.map((level) => (
                          <div key={level} className="flex items-center gap-2">
                            <span className="w-16 shrink-0 font-mono text-2xs text-muted-foreground">
                              {level}
                            </span>
                            <Input
                              value={reasoning.wireValues[level] ?? ""}
                              onChange={(event) =>
                                setReasoning((prev) => ({
                                  ...prev,
                                  wireValues: {
                                    ...prev.wireValues,
                                    [level]: event.target.value,
                                  },
                                }))
                              }
                              placeholder={implicitWireValue(level)}
                              spellCheck={false}
                              className="h-7 font-mono text-xs"
                              aria-label={`${t("pi.wireValuesTitle")}: ${level}`}
                              disabled={savingCreds || loadingCreds}
                            />
                          </div>
                        ))}
                        <p className="text-2xs text-muted-foreground">
                          {t("pi.wireValuesHint")}
                        </p>
                      </div>
                    )}
                  </div>
                )}
              </>
            )}
          </AgentPanelCard>
        )}

        <AgentPanelCard>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.thinkingLabel")}
            </label>
            <Select
              value={effectiveThinkingLevel || "off"}
              onValueChange={(value) => setThinkingLevel(value)}
              // A model with no reasoning has exactly one reachable level, so the
              // control would be a lie.
              disabled={
                savingCreds || loadingCreds || (isCustom && !reasoning.enabled)
              }
            >
              <SelectTrigger className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent align="start">
                {availableLevels.map((level) => (
                  <SelectItem key={level} value={level}>
                    {t(`pi.thinking.${level}`)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {!isCustom && effectiveProvider && trimmedModel && (
              <PiModelLevelsHint
                model={trimmedModel}
                catalog={currentCatalog}
                levels={catalogLevels}
                requested={requestedLevel}
                clamped={clampedLevel}
              />
            )}
            {defaultLevelUnlisted && (
              <p className="text-2xs text-destructive">
                {t("pi.defaultLevelUnlisted")}
              </p>
            )}
          </div>
        </AgentPanelCard>

        <AgentPanelCard>
          <div className="space-y-1.5">
            <label className="text-2xs text-muted-foreground">
              {t("pi.apiKeyLabel")}
            </label>
            <div className="flex items-center gap-2">
              <Input
                type={showKey ? "text" : "password"}
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                placeholder={
                  providerHasKey ? t("pi.apiKeySetPlaceholder") : "sk-..."
                }
                disabled={savingCreds || loadingCreds}
              />
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => setShowKey((prev) => !prev)}
                title={
                  showKey ? t("actions.hideApiKey") : t("actions.showApiKey")
                }
              >
                {showKey ? (
                  <EyeOff className="h-3.5 w-3.5" />
                ) : (
                  <Eye className="h-3.5 w-3.5" />
                )}
              </Button>
            </div>
            <p className="text-2xs text-muted-foreground">
              {t("pi.apiKeyHint")}
            </p>
          </div>
        </AgentPanelCard>

        <AgentPanelSaveBar>
          <Button
            type="button"
            size="sm"
            onClick={handleSaveCreds}
            disabled={
              savingCreds ||
              loadingCreds ||
              credsIncomplete ||
              invalidSavedAgentDir
            }
            className="gap-1.5"
          >
            {savingCreds ? (
              <>
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                {t("actions.saving")}
              </>
            ) : (
              <>
                <Save className="h-3.5 w-3.5" />
                {t("pi.saveConfig")}
              </>
            )}
          </Button>
        </AgentPanelSaveBar>
      </AgentPanelGroup>
    </div>
  )
}
