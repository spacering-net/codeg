// Grok's settings in config.toml: what the page shows and what it sends.

import type { GrokSettings, GrokStructuredConfig } from "@/lib/types"

import { sameModelIds } from "./common"

/** Grok custom-model `api_backend` options (docs.x.ai). Default `responses` —
 * what Grok's own build models use; a BYO OpenAI-compatible proxy would pick
 * `chat_completions`, an Anthropic-format endpoint `messages`. */
export const GROK_DEFAULT_API_BACKEND = "responses"
/** Where Grok goes for a custom model with no `base_url`. */
export const GROK_DEFAULT_BASE_URL = "https://api.x.ai/v1"

/**
 * Reasoning-effort levels offered as chips for a Grok custom model's
 * `reasoning_efforts`. Each is one of Grok's canonical levels and reaches the
 * provider exactly as written. Unlike Kimi there is no free-text level: Grok
 * rejects an unknown one, and drops the model's WHOLE list with it (verified
 * against 1.0.62, 1.0.70 and 1.0.77). `none` is left out because next to real
 * levels it reads as "declare none"; a hand-written one still shows as an extra
 * chip.
 */
export const GROK_REASONING_EFFORT_LEVELS = [
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
]

/** The chips to render: the canonical levels plus any other level the draft
 * holds (hand-written in config.toml), so it stays visible and removable
 * instead of silently riding along. */
export function grokReasoningEffortChoices(levels: string[]): string[] {
  const extra = levels.filter(
    (level, index) =>
      !GROK_REASONING_EFFORT_LEVELS.includes(level) &&
      levels.indexOf(level) === index
  )
  return [...GROK_REASONING_EFFORT_LEVELS, ...extra]
}

/** Toggle one chip. Turning a level off drops every copy of it; turning one on
 * rebuilds the list in chip order (low→high, extras last), so the written list
 * reads like Grok's own — and its first level is where a session starts when
 * no default reasoning effort is set. */
export function toggleGrokReasoningEffort(
  levels: string[],
  level: string
): string[] {
  if (levels.includes(level)) return levels.filter((l) => l !== level)
  return grokReasoningEffortChoices(levels).filter(
    (l) => l === level || levels.includes(l)
  )
}

/** What config.toml holds, as a save sends it: every field of one is written,
 *  so a change to one of them sends the others as they are. */
export function grokConfigOf(
  settings: GrokSettings | null
): GrokStructuredConfig {
  return {
    permissionMode: settings?.permission_mode ?? null,
    defaultReasoningEffort: settings?.default_reasoning_effort ?? null,
    customModelId: settings?.custom_model_id ?? null,
    customBaseUrl: settings?.custom_base_url ?? null,
    customApiKey: settings?.custom_api_key ?? null,
    customApiBackend: settings?.custom_api_backend ?? null,
    customContextWindow: settings?.custom_context_window ?? null,
    // `null` leaves them as they are.
    customReasoningEfforts: null,
    autoCompactThresholdPercent:
      settings?.auto_compact_threshold_percent ?? null,
  }
}

const NOTHING_SET: GrokSettings = {
  default_reasoning_effort: null,
  permission_mode: null,
  custom_model_id: null,
  custom_base_url: null,
  custom_api_key: null,
  custom_api_backend: null,
  custom_context_window: null,
  custom_reasoning_efforts: [],
  auto_compact_threshold_percent: null,
}

type GrokDefaults = Pick<
  GrokSettings,
  | "permission_mode"
  | "default_reasoning_effort"
  | "auto_compact_threshold_percent"
>

/** Changes the settings that are not about the endpoint: what is sent, and
 *  what the page shows of it. */
export function grokDefaultsChange(
  held: GrokSettings | null,
  patch: Partial<GrokDefaults>
): { config: GrokStructuredConfig; shown: GrokSettings } {
  const shown = { ...(held ?? NOTHING_SET), ...patch }
  return { config: grokConfigOf(shown), shown }
}

/** A percentage as typed: empty is `null` (not set), anything that is no
 *  number of 0 to 100 `undefined`. */
export function parsePercent(text: string): number | null | undefined {
  const trimmed = text.trim()
  if (!trimmed) return null
  if (!/^\d+$/.test(trimmed)) return undefined
  const percent = Number(trimmed)
  return percent <= 100 ? percent : undefined
}

/** The endpoint of the user's own, as its form holds it. */
export interface GrokEndpoint {
  modelId: string
  baseUrl: string
  apiKey: string
  apiBackend: string
  contextWindow: string
  reasoningEfforts: string[]
  /** The endpoint's other models. */
  extraModels: string[]
}

export function grokEndpointOf(settings: GrokSettings | null): GrokEndpoint {
  return {
    modelId: settings?.custom_model_id ?? "",
    baseUrl: settings?.custom_base_url ?? "",
    apiKey: settings?.custom_api_key ?? "",
    apiBackend: settings?.custom_api_backend ?? GROK_DEFAULT_API_BACKEND,
    contextWindow: settings?.custom_context_window?.toString() ?? "",
    reasoningEfforts: settings?.custom_reasoning_efforts ?? [],
    extraModels: settings?.custom_extra_models ?? [],
  }
}

/** Stores the endpoint; without a model it is taken out. Levels and other
 *  models are only sent once they moved: `null` leaves what the file has. */
export function grokEndpointChange(
  held: GrokSettings | null,
  form: GrokEndpoint
): GrokStructuredConfig {
  const modelId = form.modelId.trim()
  const kept = grokConfigOf(held)
  if (!modelId) {
    return {
      ...kept,
      customModelId: null,
      customBaseUrl: null,
      customApiKey: null,
      customApiBackend: null,
      customContextWindow: null,
    }
  }
  const stored = grokEndpointOf(held)
  const contextWindow = Number.parseInt(form.contextWindow, 10)
  return {
    ...kept,
    customModelId: modelId,
    customBaseUrl: form.baseUrl.trim() || null,
    customApiKey: form.apiKey.trim() || null,
    customApiBackend: form.apiBackend || GROK_DEFAULT_API_BACKEND,
    customContextWindow: contextWindow > 0 ? contextWindow : null,
    customReasoningEfforts: sameModelIds(
      form.reasoningEfforts,
      stored.reasoningEfforts
    )
      ? null
      : form.reasoningEfforts,
    ...(sameModelIds(form.extraModels, stored.extraModels)
      ? {}
      : { customExtraModels: form.extraModels }),
  }
}
