// Claude Code: which settings live in its variables, which in settings.json,
// and what the page shows of them.

import type { AcpAgentInfo } from "@/lib/types"

import {
  findVariable,
  parseConfigJsonText,
  variablesOf,
  type JsonObject,
} from "./config-json"
import type { EnvPatch } from "./use-agents"
import type { SettingsFileChange } from "./use-settings-file"

/**
 * How Claude Code shows its thinking. By default a thinking block carries only
 * the notes Claude writes between tool calls; `summarized` adds summaries of
 * the reasoning itself. Display decides what comes back, not what is billed.
 */
const THINKING_DISPLAY = "CLAUDE_CODE_THINKING_DISPLAY"
const THINKING_SUMMARIZED = "summarized"

/** The models of Claude's own settings, by the variable that holds each. */
const CLAUDE_MODEL_VARIABLES = {
  main: "ANTHROPIC_MODEL",
  reasoning: "ANTHROPIC_REASONING_MODEL",
  haiku: "ANTHROPIC_DEFAULT_HAIKU_MODEL",
  sonnet: "ANTHROPIC_DEFAULT_SONNET_MODEL",
  opus: "ANTHROPIC_DEFAULT_OPUS_MODEL",
  fable: "ANTHROPIC_DEFAULT_FABLE_MODEL",
  customOption: "ANTHROPIC_CUSTOM_MODEL_OPTION",
  customOptionName: "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
  customOptionDescription: "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
} as const
type ClaudeModelKey = keyof typeof CLAUDE_MODEL_VARIABLES
export type ClaudeModels = Record<ClaudeModelKey, string>

const ATTRIBUTION_HEADER = "CLAUDE_CODE_ATTRIBUTION_HEADER"
const NO_NONESSENTIAL_TRAFFIC = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"
const ON = "1"
const OFF = "0"
// Claude Code's own defaults are the opposite of these: they are written with
// the first setting saved here, so what the switches show is what applies.
const FLAG_DEFAULTS: Record<string, string> = {
  [ATTRIBUTION_HEADER]: OFF,
  [NO_NONESSENTIAL_TRAFFIC]: ON,
}
// Claude Code asks its endpoint for `/v1/models` and adds the ids that name
// Claude or Anthropic to /model. Read as set or not: "0" turns it on too.
const GATEWAY_DISCOVERY = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"

/** Top-level keys of settings.json for how long the prompt cache lives (`"5m"`
 *  or `"1h"`): of the main conversation, and of sub-agents, workflows and
 *  background helpers. Not set: Claude's own default. */
export const PROMPT_CACHE_KEY = "promptCacheTtl"
export const SUBAGENT_PROMPT_CACHE_KEY = "subagentPromptCacheTtl"
const ONE_HOUR = "1h"
export type PromptCacheKey =
  | typeof PROMPT_CACHE_KEY
  | typeof SUBAGENT_PROMPT_CACHE_KEY

// After each turn Claude Code asks the model what the user may say next; Codeg
// offers it in the composer. The variable wins over the key of settings.json,
// which Claude's own /config writes (2.1.358).
const PROMPT_SUGGESTIONS = "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"
const PROMPT_SUGGESTIONS_KEY = "promptSuggestionEnabled"
const FALSY = ["0", "false", "no", "off"]

export interface ClaudeSettings {
  thinkingSummaries: boolean
  promptSuggestions: boolean
  attributionHeader: boolean
  noNonessentialTraffic: boolean
  gatewayDiscovery: boolean
  promptCache: Record<PromptCacheKey, boolean>
  models: ClaudeModels
  /** The endpoint of Claude's own settings, and its key as it may be shown. */
  endpoint: { baseUrl: string; token: string }
  /** Why settings.json can't be read; it is changed by hand then. */
  error: string | null
}

type Stored = Pick<AcpAgentInfo, "env" | "config_json">

export function claudeSettings(agent: Stored): ClaudeSettings {
  const { config, error } = parseConfigJsonText(agent.config_json ?? "")
  const env = variablesOf(agent)
  const flag = (key: string) => (env[key]?.trim() || FLAG_DEFAULTS[key]) === ON
  const models = Object.fromEntries(
    Object.entries(CLAUDE_MODEL_VARIABLES).map(([key, name]) => [
      key,
      findVariable(env, name),
    ])
  ) as ClaudeModels
  return {
    // Read by Codeg's side of Claude, not by settings.json.
    thinkingSummaries: agent.env[THINKING_DISPLAY] === THINKING_SUMMARIZED,
    promptSuggestions: env[PROMPT_SUGGESTIONS]?.trim()
      ? !FALSY.includes(env[PROMPT_SUGGESTIONS].trim().toLowerCase())
      : config[PROMPT_SUGGESTIONS_KEY] !== false,
    attributionHeader: flag(ATTRIBUTION_HEADER),
    noNonessentialTraffic: flag(NO_NONESSENTIAL_TRAFFIC),
    gatewayDiscovery: Boolean(env[GATEWAY_DISCOVERY]?.trim()),
    promptCache: {
      // Claude refuses anything but the two values, so nothing else is "on".
      [PROMPT_CACHE_KEY]: config[PROMPT_CACHE_KEY] === ONE_HOUR,
      [SUBAGENT_PROMPT_CACHE_KEY]:
        config[SUBAGENT_PROMPT_CACHE_KEY] === ONE_HOUR,
    },
    models,
    endpoint: {
      baseUrl: findVariable(env, "ANTHROPIC_BASE_URL"),
      token: findVariable(env, "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"),
    },
    error,
  }
}

/** With the first variable stored here go the switches that have none yet. */
function withFlags(agent: Stored, patch: EnvPatch): EnvPatch {
  const held = variablesOf(agent)
  const flags = Object.entries(FLAG_DEFAULTS).filter(
    ([key]) => !held[key]?.trim()
  )
  return { ...Object.fromEntries(flags), ...patch }
}

export type ClaudeFlag =
  | "attributionHeader"
  | "noNonessentialTraffic"
  | "gatewayDiscovery"

export function claudeFlagChange(
  agent: Stored,
  flag: ClaudeFlag,
  on: boolean
): EnvPatch {
  switch (flag) {
    case "attributionHeader":
      return withFlags(agent, { [ATTRIBUTION_HEADER]: on ? ON : OFF })
    case "noNonessentialTraffic":
      return withFlags(agent, { [NO_NONESSENTIAL_TRAFFIC]: on ? ON : OFF })
    case "gatewayDiscovery":
      return withFlags(agent, { [GATEWAY_DISCOVERY]: on ? ON : null })
  }
}

export function claudeModelsChange(
  agent: Stored,
  models: Partial<ClaudeModels>
): EnvPatch {
  const patch: EnvPatch = {}
  for (const [key, name] of Object.entries(CLAUDE_MODEL_VARIABLES)) {
    patch[name] = models[key as ClaudeModelKey]?.trim() || null
  }
  return withFlags(agent, patch)
}

/** This one is for Codeg's side of Claude: settings.json has no part in it. */
export function thinkingSummariesChange(on: boolean): EnvPatch {
  return { [THINKING_DISPLAY]: on ? THINKING_SUMMARIZED : null }
}

/** Off by the variable: it holds for the logins with a folder of their own
 *  too. On is Claude's default, so whatever turned it off goes. */
export function promptSuggestionsChange(on: boolean): SettingsFileChange {
  return on
    ? {
        env: { [PROMPT_SUGGESTIONS]: null },
        config: { [PROMPT_SUGGESTIONS_KEY]: null },
      }
    : { env: { [PROMPT_SUGGESTIONS]: "false" } }
}

export function promptCacheChange(
  key: PromptCacheKey,
  oneHour: boolean
): JsonObject {
  return { [key]: oneHour ? ONE_HOUR : null }
}
