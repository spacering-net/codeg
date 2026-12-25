// Each agent's important fields (base URL, key, models) in env/config.

import type { AgentType } from "@/lib/types"
import {
  TRAE_HOST_ENV,
  TRAE_PAT_ENV,
} from "@/components/settings/trae-config-panel"
import { COMMAND_CODE_API_KEY_ENV } from "@/components/settings/command-code-config-panel"

import {
  CLAUDE_MODEL_ENV_KEYS,
  CLAUDE_ATTRIBUTION_HEADER_ENV_KEY,
  CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY,
  CLAUDE_ENV_FLAG_ON,
  CLAUDE_SEND_ATTRIBUTION_HEADER_DEFAULT,
  CLAUDE_DISABLE_NONESSENTIAL_TRAFFIC_DEFAULT,
  CLAUDE_GATEWAY_DISCOVERY_ENV_KEY,
} from "./claude"
import type { AgentDraft } from "./agent-draft"
import { patchEnvText } from "./env"
import { GEMINI_ENV_KEYS } from "./gemini"
import {
  parseConfigJsonText,
  envFromConfig,
  pickFirstString,
  findEnvValue,
} from "./config-json"

interface ImportantEnvKeys {
  apiBaseUrl: string[]
  apiKey: string[]
  model: string[]
}

type ClaudeModelKey = keyof typeof CLAUDE_MODEL_ENV_KEYS
export type ImportantConfigKey =
  | "apiBaseUrl"
  | "apiKey"
  | "model"
  | ClaudeModelKey
type ImportantDraftPatch = Partial<Pick<AgentDraft, ImportantConfigKey>>

export function importantEnvKeysByAgent(
  agentType: AgentType
): ImportantEnvKeys {
  if (agentType === "zcode") {
    return { apiBaseUrl: [], apiKey: [], model: [] }
  }
  if (agentType === "claude_code") {
    return {
      apiBaseUrl: ["ANTHROPIC_BASE_URL", "OPENAI_BASE_URL", "API_BASE_URL"],
      apiKey: ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "OPENAI_API_KEY"],
      model: ["ANTHROPIC_MODEL", "OPENAI_MODEL", "MODEL"],
    }
  }
  if (agentType === "gemini") {
    return {
      apiBaseUrl: ["GOOGLE_GEMINI_BASE_URL", "GEMINI_BASE_URL", "API_BASE_URL"],
      apiKey: [
        GEMINI_ENV_KEYS.geminiApiKey,
        GEMINI_ENV_KEYS.googleApiKey,
        GEMINI_ENV_KEYS.legacyGeminiApiKey,
        "API_KEY",
      ],
      model: ["GEMINI_MODEL", "MODEL"],
    }
  }
  if (agentType === "grok") {
    // Grok's non-interactive credential is XAI_API_KEY (mirrors the backend
    // `agent_env_keys(Grok)`). Model/endpoint have working env overrides too:
    // GROK_DEFAULT_MODEL and GROK_XAI_API_BASE_URL (both read by the Grok binary;
    // XAI_API_BASE_URL is also accepted). XAI_MODEL is NOT read by Grok.
    return {
      apiBaseUrl: ["GROK_XAI_API_BASE_URL", "XAI_API_BASE_URL", "API_BASE_URL"],
      // Only XAI_API_KEY is a real Grok credential; the generic API_KEY alias is
      // NOT read by Grok, so including it would let the auth panel report
      // "configured" for a key the agent never uses.
      apiKey: ["XAI_API_KEY"],
      model: ["GROK_DEFAULT_MODEL", "MODEL"],
    }
  }
  if (agentType === "deepseek") {
    // The endpoint knob is DEEPSEEK_BASE_URL (read per request by the
    // `llm-deepseek` adapter through the launch-environment snapshot, which
    // falls back to `process.env`). DEEPSEEK_ACP_PROVIDER is NOT it — that's
    // the provider ROUTE id, so binding a model provider to it would write a
    // URL into a registry key. Mirrors the backend `agent_env_keys(DeepSeek)`;
    // generic OPENAI_*/API_KEY aliases are NOT read.
    return {
      apiBaseUrl: ["DEEPSEEK_BASE_URL"],
      apiKey: ["DEEPSEEK_API_KEY"],
      model: ["DEEPSEEK_ACP_MODEL"],
    }
  }
  if (agentType === "antigravity") {
    // A bound model provider's gateway and key, and the CLI's default model.
    // The Google credentials are the Antigravity panel's, per auth method.
    // Mirrors the backend `agent_env_keys(Antigravity)`.
    return {
      apiBaseUrl: ["AGY_LLM_GATEWAY_URL"],
      apiKey: ["AGY_LLM_GATEWAY_API_KEY"],
      model: ["AGY_ACP_DEFAULT_MODEL"],
    }
  }
  if (agentType === "qoder") {
    // `QODER_PERSONAL_ACCESS_TOKEN` is Qoder's non-interactive credential
    // ("设置后自动使用 PAT 认证" in the CLI package's own README) and the only
    // way to authenticate a headless/server/Docker install, where the
    // `qoder login` browser flow cannot run. `QODER_MODEL` is the env twin of
    // `-m/--model`. There is no endpoint var at all: Qoder reaches models
    // through its own service, and a key the account brings (BYOK, where
    // Qoder allows it) is set up in Qoder itself — so an EMPTY list here hides
    // that field rather than offering a box whose value nothing reads (see
    // `importantFieldsFor`).
    // Generic OPENAI_*/API_KEY aliases are deliberately absent: Qoder reads
    // neither, and listing them would let the panel report "configured" off a
    // key that never reaches it. Mirrors the backend `agent_env_keys(Qoder)`.
    return {
      apiBaseUrl: [],
      apiKey: ["QODER_PERSONAL_ACCESS_TOKEN"],
      model: ["QODER_MODEL"],
    }
  }
  if (agentType === "kiro") {
    // `KIRO_API_KEY` is Kiro CLI's non-interactive sign-in (its headless mode
    // requires it; an interactive `kiro-cli login` covers the desktop). There
    // is no endpoint or model env — the model is picked per session over ACP —
    // so both lists stay empty and the panel shows only the key. Mirrors the
    // backend `agent_env_keys(Kiro)`.
    return {
      apiBaseUrl: [],
      apiKey: ["KIRO_API_KEY"],
      model: [],
    }
  }
  if (agentType === "trae") {
    // TRAE CLI's non-interactive sign-in is its personal access token, which
    // codeg exchanges through TRAE's PAT auth method when a session starts;
    // `TRAECLI_HOST` is the API URL of an enterprise's own deployment. The
    // model is picked per session over ACP, so there is no model env. Generic
    // OPENAI_*/API_KEY aliases are absent: TRAE CLI reads neither. Mirrors the
    // backend `agent_env_keys(Trae)`.
    return {
      apiBaseUrl: [TRAE_HOST_ENV],
      apiKey: [TRAE_PAT_ENV],
      model: [],
    }
  }
  if (agentType === "minimax_code") {
    // Reuse mcode's own configuration and authentication. Do not offer
    // generic OpenAI fields that the native CLI does not consume.
    return { apiBaseUrl: [], apiKey: [], model: [] }
  }
  if (agentType === "command_code") {
    // Command Code's non-interactive sign-in is `COMMAND_CODE_API_KEY`, which
    // it reads ahead of the login `command-code login` stores. It talks only
    // to its own service and the model is picked per session over ACP, so
    // there is no endpoint or model env. Generic OPENAI_*/API_KEY aliases are
    // absent: Command Code reads neither. Mirrors the backend
    // `agent_env_keys(CommandCode)`.
    return {
      apiBaseUrl: [],
      apiKey: [COMMAND_CODE_API_KEY_ENV],
      model: [],
    }
  }
  return {
    apiBaseUrl: ["OPENAI_BASE_URL", "API_BASE_URL"],
    apiKey: ["OPENAI_API_KEY", "API_KEY"],
    model: ["OPENAI_MODEL", "MODEL"],
  }
}

/**
 * Which of the three generic env fields this agent actually has a variable for.
 *
 * An empty list in {@link importantEnvKeysByAgent} means "this agent reads no
 * env var for that slot" — Qoder, for instance, has no endpoint override (a
 * key the account brings is set up in Qoder, not passed in). Rendering the input anyway offers a box whose
 * value nothing will ever read, and (before `patchEnvByImportantKey` guarded
 * it) wrote the typed value to an env var literally named `undefined`.
 */
export function importantFieldsFor(agentType: AgentType): {
  apiBaseUrl: boolean
  apiKey: boolean
  model: boolean
} {
  const keys = importantEnvKeysByAgent(agentType)
  return {
    apiBaseUrl: keys.apiBaseUrl.length > 0,
    apiKey: keys.apiKey.length > 0,
    model: keys.model.length > 0,
  }
}

export function extractImportantConfigValues(
  agentType: AgentType,
  env: Record<string, string>,
  configText: string
): {
  apiBaseUrl: string
  apiKey: string
  model: string
  claudeMainModel: string
  claudeReasoningModel: string
  claudeDefaultHaikuModel: string
  claudeDefaultSonnetModel: string
  claudeDefaultOpusModel: string
  claudeDefaultFableModel: string
  claudeCustomModelOption: string
  claudeCustomModelOptionName: string
  claudeCustomModelOptionDescription: string
  claudeSendAttributionHeader: boolean
  claudeDisableNonessentialTraffic: boolean
  claudeGatewayDiscovery: boolean
  configError: string | null
} {
  const parseResult = parseConfigJsonText(configText)
  const config = parseResult.config
  const keys = importantEnvKeysByAgent(agentType)

  const configEnv = envFromConfig(config)
  const mergedEnv = { ...env, ...configEnv }

  const apiBaseUrl =
    pickFirstString(config, ["apiBaseUrl", "api_base_url"]) ??
    findEnvValue(mergedEnv, keys.apiBaseUrl)
  const apiKey =
    pickFirstString(config, ["apiKey", "api_key"]) ??
    findEnvValue(mergedEnv, keys.apiKey)
  const model =
    pickFirstString(config, ["model", "model_name"]) ??
    findEnvValue(mergedEnv, keys.model)
  const claudeMainModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeMainModel,
  ])
  const claudeReasoningModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeReasoningModel,
  ])
  const claudeDefaultHaikuModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeDefaultHaikuModel,
  ])
  const claudeDefaultSonnetModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeDefaultSonnetModel,
  ])
  const claudeDefaultOpusModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeDefaultOpusModel,
  ])
  const claudeDefaultFableModel = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeDefaultFableModel,
  ])
  const claudeCustomModelOption = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOption,
  ])
  const claudeCustomModelOptionName = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOptionName,
  ])
  const claudeCustomModelOptionDescription = findEnvValue(mergedEnv, [
    CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOptionDescription,
  ])

  // Present in env → on iff value is "1"; absent → the toggle's default.
  const attributionRaw = findEnvValue(mergedEnv, [
    CLAUDE_ATTRIBUTION_HEADER_ENV_KEY,
  ])
  const claudeSendAttributionHeader =
    agentType === "claude_code"
      ? attributionRaw
        ? attributionRaw === CLAUDE_ENV_FLAG_ON
        : CLAUDE_SEND_ATTRIBUTION_HEADER_DEFAULT
      : false
  const nonessentialRaw = findEnvValue(mergedEnv, [
    CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY,
  ])
  const claudeDisableNonessentialTraffic =
    agentType === "claude_code"
      ? nonessentialRaw
        ? nonessentialRaw === CLAUDE_ENV_FLAG_ON
        : CLAUDE_DISABLE_NONESSENTIAL_TRAFFIC_DEFAULT
      : false

  const claudeGatewayDiscovery =
    agentType === "claude_code" &&
    Boolean(findEnvValue(mergedEnv, [CLAUDE_GATEWAY_DISCOVERY_ENV_KEY]))

  return {
    apiBaseUrl: apiBaseUrl ?? "",
    apiKey: apiKey ?? "",
    model: model ?? "",
    claudeMainModel: agentType === "claude_code" ? (claudeMainModel ?? "") : "",
    claudeReasoningModel:
      agentType === "claude_code" ? claudeReasoningModel : "",
    claudeDefaultHaikuModel:
      agentType === "claude_code" ? claudeDefaultHaikuModel : "",
    claudeDefaultSonnetModel:
      agentType === "claude_code" ? claudeDefaultSonnetModel : "",
    claudeDefaultOpusModel:
      agentType === "claude_code" ? claudeDefaultOpusModel : "",
    claudeDefaultFableModel:
      agentType === "claude_code" ? claudeDefaultFableModel : "",
    claudeCustomModelOption:
      agentType === "claude_code" ? claudeCustomModelOption : "",
    claudeCustomModelOptionName:
      agentType === "claude_code" ? claudeCustomModelOptionName : "",
    claudeCustomModelOptionDescription:
      agentType === "claude_code" ? claudeCustomModelOptionDescription : "",
    claudeSendAttributionHeader,
    claudeDisableNonessentialTraffic,
    claudeGatewayDiscovery,
    configError: parseResult.error,
  }
}

export function patchImportantConfigText(
  agentType: AgentType,
  configText: string,
  patch: ImportantDraftPatch
): {
  configText: string
  recoveredFromInvalid: boolean
} {
  const parseResult = parseConfigJsonText(configText)
  const config = parseResult.error ? {} : { ...parseResult.config }

  const assignOrRemove = (key: string, value: string | undefined) => {
    const trimmed = value?.trim() ?? ""
    if (!trimmed) {
      delete config[key]
      return
    }
    config[key] = trimmed
  }

  if (agentType === "claude_code") {
    // Claude Code: write apiBaseUrl/apiKey into config.env, not root
    const env =
      typeof config.env === "object" && config.env && !Array.isArray(config.env)
        ? { ...(config.env as Record<string, unknown>) }
        : {}
    const assignEnv = (key: string, value: string | undefined) => {
      const trimmed = value?.trim() ?? ""
      if (!trimmed) {
        delete env[key]
        return
      }
      env[key] = trimmed
    }
    // Remove root-level apiBaseUrl/apiKey if present (legacy cleanup)
    delete config.apiBaseUrl
    delete config.apiKey
    assignEnv("ANTHROPIC_BASE_URL", patch.apiBaseUrl)
    assignEnv("ANTHROPIC_AUTH_TOKEN", patch.apiKey)

    assignEnv(CLAUDE_MODEL_ENV_KEYS.claudeMainModel, patch.claudeMainModel)
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeReasoningModel,
      patch.claudeReasoningModel
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeDefaultHaikuModel,
      patch.claudeDefaultHaikuModel
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeDefaultSonnetModel,
      patch.claudeDefaultSonnetModel
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeDefaultOpusModel,
      patch.claudeDefaultOpusModel
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeDefaultFableModel,
      patch.claudeDefaultFableModel
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOption,
      patch.claudeCustomModelOption
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOptionName,
      patch.claudeCustomModelOptionName
    )
    assignEnv(
      CLAUDE_MODEL_ENV_KEYS.claudeCustomModelOptionDescription,
      patch.claudeCustomModelOptionDescription
    )

    if (Object.keys(env).length === 0) {
      delete config.env
    } else {
      config.env = env
    }
  } else {
    assignOrRemove("apiBaseUrl", patch.apiBaseUrl)
    assignOrRemove("apiKey", patch.apiKey)
    assignOrRemove("model", patch.model)
  }

  return {
    configText:
      Object.keys(config).length === 0 ? "" : JSON.stringify(config, null, 2),
    recoveredFromInvalid: Boolean(parseResult.error),
  }
}

export function patchEnvByImportantKey(
  agentType: AgentType,
  envText: string,
  key: ImportantConfigKey,
  value: string
): string {
  const keys = importantEnvKeysByAgent(agentType)
  // The FIRST key of each list is the one codeg writes; the rest are aliases it
  // only reads. An agent that has no env var for a slot leaves that list empty,
  // and `[0]` is then `undefined` — which `patchEnvText` would happily write as
  // an env var literally named `undefined`, silently swallowing what the user
  // typed. `writeKey` turns that into a no-op instead; the field is also hidden
  // (see `importantFieldsFor`), so this is the belt to that suspenders.
  const writeKey = (candidates: string[]): string | undefined => candidates[0]
  const patch = (candidates: string[]): string => {
    const target = writeKey(candidates)
    return target ? patchEnvText(envText, { [target]: value }) : envText
  }
  if (key === "apiBaseUrl") {
    return patch(keys.apiBaseUrl)
  }
  if (key === "apiKey") {
    return patch(keys.apiKey)
  }
  if (key === "model") {
    return patch(keys.model)
  }
  return patchEnvText(envText, { [CLAUDE_MODEL_ENV_KEYS[key]]: value })
}

export function applyImportantFieldToDraft(
  draft: AgentDraft,
  key: ImportantConfigKey,
  value: string
): AgentDraft {
  if (key === "apiBaseUrl") return { ...draft, apiBaseUrl: value }
  if (key === "apiKey") return { ...draft, apiKey: value }
  if (key === "model") return { ...draft, model: value }
  if (key === "claudeMainModel") return { ...draft, claudeMainModel: value }
  if (key === "claudeReasoningModel") {
    return { ...draft, claudeReasoningModel: value }
  }
  if (key === "claudeDefaultHaikuModel") {
    return { ...draft, claudeDefaultHaikuModel: value }
  }
  if (key === "claudeDefaultSonnetModel") {
    return { ...draft, claudeDefaultSonnetModel: value }
  }
  if (key === "claudeDefaultOpusModel") {
    return { ...draft, claudeDefaultOpusModel: value }
  }
  if (key === "claudeDefaultFableModel") {
    return { ...draft, claudeDefaultFableModel: value }
  }
  if (key === "claudeCustomModelOption") {
    return { ...draft, claudeCustomModelOption: value }
  }
  if (key === "claudeCustomModelOptionName") {
    return { ...draft, claudeCustomModelOptionName: value }
  }
  return { ...draft, claudeCustomModelOptionDescription: value }
}

export function buildImportantPatchFromDraft(
  draft: AgentDraft
): ImportantDraftPatch {
  return {
    apiBaseUrl: draft.apiBaseUrl,
    apiKey: draft.apiKey,
    model: draft.model,
    claudeMainModel: draft.claudeMainModel,
    claudeReasoningModel: draft.claudeReasoningModel,
    claudeDefaultHaikuModel: draft.claudeDefaultHaikuModel,
    claudeDefaultSonnetModel: draft.claudeDefaultSonnetModel,
    claudeDefaultOpusModel: draft.claudeDefaultOpusModel,
    claudeDefaultFableModel: draft.claudeDefaultFableModel,
    claudeCustomModelOption: draft.claudeCustomModelOption,
    claudeCustomModelOptionName: draft.claudeCustomModelOptionName,
    claudeCustomModelOptionDescription:
      draft.claudeCustomModelOptionDescription,
  }
}
