// Cline's providers, sign-in commands and config values.

import { normalizeModelIds } from "@/lib/types"

import { parseConfigJsonText } from "./config-json"

/** Cline provider ids, as the CLI's own registry keys them (`cline auth -p`).
 *
 * `openai-compatible` is NOT interchangeable with `openai`: the `auth`
 * subcommand aliases the latter, but the ACP path does not, so an `openai`
 * selection reaches `session/new` as an unknown provider with an empty model
 * list. The backend's `normalize_cline_provider_id` maps the legacy value on
 * read so an existing config still lands on the right row here. */
/** Cline's own sign-in providers, labelled as its registry labels them. Their
 * credential is an OAuth token cline obtains through a device-code flow and
 * stores itself, so this panel shows the command that starts it rather than a
 * key field — and the backend neither overwrites those entries nor exports
 * `CLINE_PROVIDER`/`CLINE_API_KEY` for them (see `cline_provider_is_agent_managed`). */
export const CLINE_SIGNIN_PROVIDERS = [
  { value: "cline", label: "Cline Usage-Billing" },
  { value: "cline-pass", label: "ClinePass" },
  { value: "openai-codex", label: "OpenAI ChatGPT Subscription" },
] as const

/** Bring-your-own providers this panel can actually configure — every one is
 * authenticated by a single API key, which is all the three fields below can
 * express.
 *
 * Deliberately a subset of cline's ~50-provider registry. AWS Bedrock and GCP
 * Vertex used to be listed and never worked: cline authenticates them with
 * `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_REGION` and
 * `GOOGLE_VERTEX_PROJECT`/`GOOGLE_VERTEX_LOCATION`/`GOOGLE_APPLICATION_CREDENTIALS`
 * respectively, none of which a lone `apiKey` string can carry. They are
 * reachable through `cline auth bedrock`, and an entry made that way is read
 * back and preserved here rather than clobbered.
 *
 * `openai-compatible` is NOT interchangeable with `openai`: the `auth`
 * subcommand aliases the latter, but the ACP path does not, so an `openai`
 * selection reaches `session/new` as an unknown provider with an empty model
 * list. The backend's `normalize_cline_provider_id` maps the legacy value on
 * read so an existing config still lands on the right row here. */
/** The provider whose model ids live in Cline's `models.json`, mirroring the
 *  backend's `CLINE_CUSTOM_MODEL_PROVIDER`. */
export const CLINE_CUSTOM_MODEL_PROVIDER = "openai-compatible"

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

interface ClineImportantValues {
  provider: ClineProvider
  apiKey: string
  model: string
  baseUrl: string
  models: string[] | null
}

/** Mirrors the backend `normalize_cline_provider_id`, so a legacy `"openai"`
 * typed into the advanced JSON editor still selects a row instead of leaving the
 * provider dropdown blank. */
function normalizeClineProvider(provider: string): ClineProvider {
  return provider === "openai" ? "openai-compatible" : provider
}

export function extractClineImportantValues(
  configText: string
): ClineImportantValues {
  const parseResult = parseConfigJsonText(configText)
  const config = parseResult.config
  return {
    provider: normalizeClineProvider(
      typeof config.apiProvider === "string" && config.apiProvider
        ? config.apiProvider
        : "anthropic"
    ),
    apiKey: typeof config.apiKey === "string" ? config.apiKey : "",
    model: typeof config.model === "string" ? config.model : "",
    baseUrl: typeof config.apiBaseUrl === "string" ? config.apiBaseUrl : "",
    models: Array.isArray(config.models)
      ? normalizeModelIds(
          config.models.filter((id): id is string => typeof id === "string")
        )
      : null,
  }
}
