// Kimi Code: the provider and model Codeg writes into its config.toml. `kimi
// acp` opens no session without a stored login, so the backend seeds a token
// next to the key; the key is what inference uses.

import type { acpUpdateKimiCodeConfig } from "@/lib/api"
import type { ProviderModelsProtocol } from "@/lib/types"

import { parseConfigJsonText } from "./config-json"

const KIMI_BASE_URL_INTERNATIONAL = "https://api.moonshot.ai/v1"
const KIMI_BASE_URL_CHINA = "https://api.moonshot.cn/v1"
/** What a Moonshot key can use, for an empty model field. */
export const KIMI_MODEL_PLACEHOLDER = "kimi-k2.7-code"

/**
 * Fallback context window, mirroring the backend's `KIMI_DEFAULT_MAX_CONTEXT_SIZE`.
 * Kimi's schema **requires** `[models.<alias>].max_context_size`: omitting it makes
 * kimi discard the whole model block, leaving `default_model` dangling so every
 * prompt ends with no reply. The backend substitutes this silently — the panel
 * pre-fills it instead, so the number the user sees is the number that gets written.
 */
export const KIMI_DEFAULT_MAX_CONTEXT = 262_144

/**
 * Context windows documented for the models Kimi ships in its own config example.
 * Used ONLY to auto-fill the max-context field on an exact model-id match — never
 * as the model picker's contents. These ids belong to the subscription-managed
 * endpoint and do NOT overlap the Moonshot open-platform naming (kimi-k2.7-code,
 * moonshot-v1-*), so anything unrecognized keeps whatever is already in the field.
 */
export const KIMI_MODEL_CONTEXT_PRESETS: Record<string, number> = {
  k3: 1_048_576,
  "kimi-for-coding": 262_144,
  "kimi-for-coding-highspeed": 262_144,
}

/** The documented context window for `modelId`, or null when unrecognized. */
export function kimiMaxContextForModel(modelId: string): number | null {
  return KIMI_MODEL_CONTEXT_PRESETS[modelId.trim()] ?? null
}

/** The six provider `type` values Kimi's config.toml `[providers]` accepts. */
export type KimiInterfaceType =
  | "kimi"
  | "openai"
  | "openai_responses"
  | "anthropic"
  | "google-genai"
  | "vertexai"
/** Native-provider credential placement: inline `api_key` vs the env sub-table. */
export type KimiNativeAuthType = "api_key" | "env"
/** Env-mode endpoint: the two Moonshot regions or a custom OpenAI-compatible URL. */
export type KimiEndpointRegion = "international" | "china" | "custom"

export interface KimiInterfaceTypeMeta {
  value: KimiInterfaceType
  /** Product label (proper noun — intentionally not localized). */
  label: string
  /** Base URL pre-filled when this interface is selected ("" → SDK default). */
  defaultBaseUrl: string
  /** vertexai authenticates via GCP ADC, so it exposes no API key field. */
  usesApiKey: boolean
  /** Whether a base URL is mandatory (an OpenAI-compatible endpoint has no
   * usable SDK default; the Anthropic/Google SDKs do). */
  requiresBaseUrl: boolean
  /** How the provider lists its models, for a type that takes an API key. */
  modelsProtocol: ProviderModelsProtocol | null
  /** Where the type's SDK goes when the base URL is left blank. */
  sdkBaseUrl: string
}

export const KIMI_INTERFACE_TYPES: KimiInterfaceTypeMeta[] = [
  {
    value: "kimi",
    label: "Kimi / Moonshot",
    defaultBaseUrl: KIMI_BASE_URL_INTERNATIONAL,
    usesApiKey: true,
    requiresBaseUrl: false,
    modelsProtocol: "openai",
    sdkBaseUrl: KIMI_BASE_URL_INTERNATIONAL,
  },
  {
    value: "openai",
    label: "OpenAI (Chat Completions)",
    defaultBaseUrl: "https://api.openai.com/v1",
    usesApiKey: true,
    requiresBaseUrl: true,
    modelsProtocol: "openai",
    sdkBaseUrl: "",
  },
  {
    value: "openai_responses",
    label: "OpenAI (Responses)",
    defaultBaseUrl: "https://api.openai.com/v1",
    usesApiKey: true,
    requiresBaseUrl: true,
    modelsProtocol: "openai",
    sdkBaseUrl: "",
  },
  {
    value: "anthropic",
    label: "Anthropic",
    defaultBaseUrl: "",
    usesApiKey: true,
    requiresBaseUrl: false,
    modelsProtocol: "anthropic",
    sdkBaseUrl: "https://api.anthropic.com",
  },
  {
    value: "google-genai",
    label: "Google Gemini",
    defaultBaseUrl: "",
    usesApiKey: true,
    requiresBaseUrl: false,
    modelsProtocol: "gemini",
    sdkBaseUrl: "https://generativelanguage.googleapis.com",
  },
  {
    value: "vertexai",
    label: "Google Vertex AI",
    defaultBaseUrl: "",
    usesApiKey: false,
    requiresBaseUrl: false,
    modelsProtocol: null,
    sdkBaseUrl: "",
  },
]

export function kimiInterfaceMeta(
  type: KimiInterfaceType
): KimiInterfaceTypeMeta {
  return (
    KIMI_INTERFACE_TYPES.find((meta) => meta.value === type) ??
    KIMI_INTERFACE_TYPES[0]
  )
}

/**
 * Region implied by an env-mode base URL: `.cn` → china, `.ai` or empty →
 * international, any other non-empty endpoint → custom (an OpenAI-compatible
 * third party such as DeepSeek / OpenRouter / a local server).
 */
export function kimiEndpointRegionFromBaseUrl(
  baseUrl: string
): KimiEndpointRegion {
  const raw = baseUrl.trim().toLowerCase()
  if (!raw) return "international"
  if (raw.includes("moonshot.cn")) return "china"
  if (raw.includes("moonshot.ai")) return "international"
  return "custom"
}

export function kimiBaseUrlForRegion(
  region: KimiEndpointRegion,
  customUrl: string
): string {
  if (region === "china") return KIMI_BASE_URL_CHINA
  if (region === "custom") return customUrl.trim()
  return KIMI_BASE_URL_INTERNATIONAL
}

/**
 * Mirror of the backend `load_kimi_code_config_json` projection. Keys are
 * deliberately NOT `apiKey` / `apiBaseUrl` / `model` / `env` so the projected
 * config.toml block never leaks back into the `KIMI_MODEL_*` runtime env.
 */
export interface KimiManagedConfig {
  interfaceType?: KimiInterfaceType
  baseUrl?: string
  key?: string
  authType?: KimiNativeAuthType
  modelId?: string
  maxContextSize?: number
  vertexProject?: string
  vertexLocation?: string
  /** `[models.<alias>].capabilities`. codeg always declares the input
   * modalities, and `thinking`/`always_thinking` when reasoning is on. */
  capabilities?: string[]
  supportEfforts?: string[]
  defaultEffort?: string
  hasManagedBlock?: boolean
  /** Whether `kimi acp`'s session gate is satisfied (a token file is present). */
  credentialPresent?: boolean
  /** Whether that gate token is codeg's synthetic one (vs a real OAuth login). */
  credentialSynthetic?: boolean
  rawConfigToml?: string
}

export function kimiConfigOf(configJson: string | null): KimiManagedConfig {
  return parseConfigJsonText(configJson ?? "").config as KimiManagedConfig
}

/** `configJson` once the whole of config.toml was written by hand; what the
 *  fields show of it is read again. */
export function withKimiToml(
  configJson: string | null,
  rawConfigToml: string
): string {
  return JSON.stringify({ ...kimiConfigOf(configJson), rawConfigToml })
}

/** Capability tokens that make `kimi acp` advertise its Thinking picker. */
const KIMI_THINKING_CAPABILITY = "thinking"
const KIMI_ALWAYS_THINKING_CAPABILITY = "always_thinking"

/**
 * Reasoning levels offered as one-click chips. NOT an enum codeg enforces —
 * kimi forwards the string to the provider unmapped, so the right set depends
 * on the model. These cover what kimi itself ships: Anthropic's budget
 * (low/medium/high) and adaptive (+max) profiles, the latest-Opus profile
 * (+xhigh), and Kimi's own catalog (low/high/max). `minimal` is there for
 * OpenAI-compatible endpoints. Anything else goes in through the custom field.
 */
export const KIMI_COMMON_EFFORTS = [
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
]

/** The form. */
export interface KimiDraft {
  interfaceType: KimiInterfaceType
  region: KimiEndpointRegion
  /** Editable endpoint for kimi+custom and for every non-kimi interface. */
  baseUrl: string
  authType: KimiNativeAuthType
  apiKey: string
  model: string
  /** Kept as a string so an in-progress edit ("26214") round-trips verbatim. */
  maxContext: string
  vertexProject: string
  vertexLocation: string
  /** Declares a thinking capability, which is the gate on kimi advertising the
   * composer's Thinking picker at all. Off ⇒ only the input modalities are
   * declared. */
  reasoningEnabled: boolean
  /** `always_thinking` rather than `thinking`: the picker loses its Off row. */
  alwaysThinking: boolean
  /** The levels the picker offers. Empty ⇒ kimi degrades it to Off/On. */
  supportEfforts: string[]
  defaultEffort: string
}

/**
 * The form of what config.toml holds. A blank `maxContextSize` materializes the
 * backend's silent fallback so the number on screen is the number that gets
 * written.
 */
export function kimiDraftFromConfig(config: KimiManagedConfig): KimiDraft {
  const interfaceType = config.interfaceType ?? "kimi"
  const capabilities = config.capabilities ?? []
  const alwaysThinking = capabilities.includes(KIMI_ALWAYS_THINKING_CAPABILITY)
  return {
    interfaceType,
    region: kimiEndpointRegionFromBaseUrl(config.baseUrl ?? ""),
    baseUrl: config.baseUrl ?? kimiInterfaceMeta(interfaceType).defaultBaseUrl,
    authType: config.authType ?? "api_key",
    apiKey: config.key ?? "",
    model: config.modelId ?? "",
    maxContext: String(config.maxContextSize ?? KIMI_DEFAULT_MAX_CONTEXT),
    vertexProject: config.vertexProject ?? "",
    vertexLocation: config.vertexLocation ?? "",
    // Mirrors kimi's own `supportsThinking`: either capability turns the
    // composer's picker on, and `always_thinking` additionally drops its Off row.
    reasoningEnabled:
      capabilities.includes(KIMI_THINKING_CAPABILITY) || alwaysThinking,
    alwaysThinking,
    supportEfforts: config.supportEfforts ?? [],
    defaultEffort: config.defaultEffort ?? "",
  }
}

/** Where the form points: Kimi's own type goes by its region, any other by the
 *  address typed. */
export function kimiBaseUrlOf(draft: KimiDraft): string {
  return draft.interfaceType === "kimi"
    ? kimiBaseUrlForRegion(draft.region, draft.baseUrl)
    : draft.baseUrl.trim()
}

type KimiUpdate = Parameters<typeof acpUpdateKimiCodeConfig>[0]

/** The save of a form without errors. */
export function kimiUpdateOf(draft: KimiDraft): KimiUpdate {
  const { usesApiKey } = kimiInterfaceMeta(draft.interfaceType)
  const { reasoningEnabled } = draft
  return {
    mode: "apikey",
    interfaceType: draft.interfaceType,
    authType: usesApiKey ? draft.authType : null,
    baseUrl: kimiBaseUrlOf(draft),
    apiKey: usesApiKey ? draft.apiKey : null,
    model: draft.model,
    maxContextSize: Number.parseInt(draft.maxContext, 10),
    // Off sends `false` and no levels, so only the input modalities are
    // declared.
    reasoningEnabled,
    alwaysThinking: reasoningEnabled && draft.alwaysThinking,
    supportEfforts: reasoningEnabled ? draft.supportEfforts : [],
    defaultEffort: reasoningEnabled ? draft.defaultEffort : null,
    vertexProject: usesApiKey ? null : draft.vertexProject,
    vertexLocation: usesApiKey ? null : draft.vertexLocation,
  }
}

/** The levels to tick: the common ones and any other the form holds. */
export function kimiEffortChoices(efforts: readonly string[]): string[] {
  return [
    ...KIMI_COMMON_EFFORTS,
    ...efforts.filter((effort) => !KIMI_COMMON_EFFORTS.includes(effort)),
  ]
}

/** Ticks or unticks a level: the list stays in its order, low to high, and a
 *  default that lost its level goes with it. */
export function toggleKimiEffort(
  draft: KimiDraft,
  effort: string
): Pick<KimiDraft, "supportEfforts" | "defaultEffort"> {
  const { supportEfforts: held } = draft
  const supportEfforts = held.includes(effort)
    ? held.filter((one) => one !== effort)
    : kimiEffortChoices([...held, effort]).filter(
        (one) => one === effort || held.includes(one)
      )
  return {
    supportEfforts,
    defaultEffort: supportEfforts.includes(draft.defaultEffort)
      ? draft.defaultEffort
      : "",
  }
}

/** The i18n key suffixes (under `AcpAgentSettings.kimiCode`) a validation rule
 * can produce. Rules return these rather than sentences, so they stay
 * locale-free and unit-testable. */
export type KimiErrorKey =
  | "errorBaseUrlRequired"
  | "errorBaseUrlInvalid"
  | "errorApiKeyRequired"
  | "errorApiKeyInvalid"
  | "errorModelRequired"
  | "errorMaxContextRequired"
  | "errorMaxContextInvalid"
  | "errorVertexProjectRequired"
  | "errorDefaultEffortUnlisted"

export type KimiErrorField =
  | "defaultEffort"
  | "baseUrl"
  | "apiKey"
  | "model"
  | "maxContext"
  | "vertexProject"

export type KimiFieldErrors = Partial<Record<KimiErrorField, KimiErrorKey>>

/**
 * What can't be stored. Mirrors what `build_kimi_managed_spec` rejects
 * server-side (model required, no newlines in the key/URL) plus the two rules
 * the backend can only paper over: a positive integer context window, and a
 * base URL that the selected interface actually needs.
 */
export function validateKimiDraft(draft: KimiDraft): KimiFieldErrors {
  const errors: KimiFieldErrors = {}
  const meta = kimiInterfaceMeta(draft.interfaceType)
  const isKimi = draft.interfaceType === "kimi"

  const effectiveBaseUrl = kimiBaseUrlOf(draft)
  const needsBaseUrl = isKimi ? draft.region === "custom" : meta.requiresBaseUrl
  if (needsBaseUrl && !effectiveBaseUrl) {
    errors.baseUrl = "errorBaseUrlRequired"
  } else if (effectiveBaseUrl && !/^https?:\/\/\S+$/i.test(effectiveBaseUrl)) {
    errors.baseUrl = "errorBaseUrlInvalid"
  }

  if (meta.usesApiKey) {
    const key = draft.apiKey.trim()
    if (!key) {
      errors.apiKey = "errorApiKeyRequired"
    } else if (/[\n\r]/.test(key)) {
      errors.apiKey = "errorApiKeyInvalid"
    }
  } else if (!draft.vertexProject.trim()) {
    errors.vertexProject = "errorVertexProjectRequired"
  }

  if (!draft.model.trim()) {
    errors.model = "errorModelRequired"
  }

  const rawContext = draft.maxContext.trim()
  if (!rawContext) {
    errors.maxContext = "errorMaxContextRequired"
  } else if (!/^\d+$/.test(rawContext) || Number.parseInt(rawContext, 10) < 1) {
    errors.maxContext = "errorMaxContextInvalid"
  }

  // A default outside the offered levels is silently clamped to the middle
  // entry by kimi, so the composer would open on a level the user never chose.
  if (
    draft.reasoningEnabled &&
    draft.defaultEffort.trim() &&
    draft.supportEfforts.length > 0 &&
    !draft.supportEfforts.includes(draft.defaultEffort.trim())
  ) {
    errors.defaultEffort = "errorDefaultEffortUnlisted"
  }

  return errors
}

/** The `KIMI_MODEL_*` env family, which `kimi acp` reads BEFORE config.toml —
 * so a leftover entry wins over what is written there. Every save clears them
 * (`clear_kimi_model_env`); the form says so while they are there. */
const KIMI_MODEL_ENV_KEYS = [
  "KIMI_MODEL_BASE_URL",
  "KIMI_MODEL_API_KEY",
  "KIMI_MODEL_NAME",
]

/** Which of the overriding env vars are currently set on the agent. */
export function kimiOverridingEnvKeys(env: Record<string, string>): string[] {
  return KIMI_MODEL_ENV_KEYS.filter((key) => (env[key] ?? "").trim() !== "")
}
