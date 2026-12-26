// Cline's providers, sign-in commands and config values.

import { normalizeModelIds } from "@/lib/types"

import { parseConfigJsonText } from "./config-json"

/** Cline's own sign-in providers, labelled as its registry labels them. Their
 *  credential is an OAuth token Cline obtains through a device-code flow and
 *  stores itself, so there is a command to show rather than a key to ask for —
 *  and the backend neither overwrites those entries nor exports
 *  `CLINE_PROVIDER`/`CLINE_API_KEY` for them (`cline_provider_is_agent_managed`).
 */
export const CLINE_SIGNIN_PROVIDERS = [
  { value: "cline", label: "Cline Usage-Billing" },
  { value: "cline-pass", label: "ClinePass" },
  { value: "openai-codex", label: "OpenAI ChatGPT Subscription" },
] as const

/** The provider whose model ids live in Cline's `models.json`, mirroring the
 *  backend's `CLINE_CUSTOM_MODEL_PROVIDER`. */
export const CLINE_CUSTOM_MODEL_PROVIDER = "openai-compatible"

/** The providers one API key is enough for: a subset of Cline's registry. AWS
 *  Bedrock and GCP Vertex take credentials of another shape and are set up with
 *  `cline auth bedrock`; an entry made that way is read back and kept.
 *
 *  `openai-compatible` is NOT interchangeable with `openai`: the `auth`
 *  subcommand aliases the latter, but the ACP path does not, so an `openai`
 *  selection reaches `session/new` as an unknown provider with no models. */
export const CLINE_BYO_PROVIDERS = [
  { value: "anthropic", label: "Anthropic" },
  { value: "openai-native", label: "OpenAI" },
  { value: "openai-compatible", label: "OpenAI Compatible" },
  { value: "openrouter", label: "OpenRouter" },
  { value: "gemini", label: "Gemini" },
  { value: "deepseek", label: "DeepSeek" },
  { value: "ollama", label: "Ollama" },
  { value: "lmstudio", label: "LM Studio" },
] as const

export type ClineProvider =
  | (typeof CLINE_SIGNIN_PROVIDERS)[number]["value"]
  | (typeof CLINE_BYO_PROVIDERS)[number]["value"]
  // A provider configured outside codeg (`cline auth bedrock`, a registry id
  // this list does not carry) still has to select a row, or saving from this
  // panel would silently retarget the user's store at whatever the dropdown
  // fell back to.
  | (string & {})

/** Whether cline owns this provider's credential (OAuth), rather than codeg.
 *  Mirrors the backend `cline_provider_is_agent_managed`. */
export function isClineSignInProvider(provider: string): boolean {
  return CLINE_SIGNIN_PROVIDERS.some((p) => p.value === provider)
}

/** The terminal command that starts (or repairs) a sign-in. cline drives a
 *  device-code flow: it prints a code and an `authkit.cline.bot/device` URL and
 *  waits for the browser half, which is why this is a command to run rather
 *  than a button to press. */
export function clineAuthCommand(provider: string): string {
  return `cline auth ${provider}`
}

/** What Codeg reads from and writes to Cline's settings: a projection of its
 *  provider store, written whole. */
export interface ClineConfig {
  provider: ClineProvider
  /** Shown masked. */
  apiKey: string
  model: string
  baseUrl: string
  /** The ids listed for an OpenAI-compatible endpoint; `null` when none were
   *  ever set. */
  models: string[] | null
}

export function clineConfigOf(configText: string | null): ClineConfig {
  const { config } = parseConfigJsonText(configText ?? "")
  const text = (key: string) => {
    const value = config[key]
    return typeof value === "string" ? value : ""
  }
  // As the backend's `normalize_cline_provider_id`: a legacy "openai" is the
  // OpenAI-compatible one.
  const provider = text("apiProvider") || "anthropic"
  return {
    provider: provider === "openai" ? CLINE_CUSTOM_MODEL_PROVIDER : provider,
    apiKey: text("apiKey"),
    model: text("model"),
    baseUrl: text("apiBaseUrl"),
    models: Array.isArray(config.models)
      ? normalizeModelIds(
          config.models.filter((id): id is string => typeof id === "string")
        )
      : null,
  }
}

export function clineConfigText(config: ClineConfig): string {
  const next: Record<string, unknown> = { apiProvider: config.provider }
  if (config.apiKey.trim()) next.apiKey = config.apiKey.trim()
  if (config.model.trim()) next.model = config.model.trim()
  if (config.baseUrl.trim()) next.apiBaseUrl = config.baseUrl.trim()
  // Only an OpenAI-compatible provider's models come from the table.
  if (
    config.provider === CLINE_CUSTOM_MODEL_PROVIDER &&
    config.models !== null
  ) {
    next.models = config.models
  }
  return JSON.stringify(next, null, 2)
}
