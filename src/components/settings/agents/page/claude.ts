// Claude Code helpers: auth modes, env flags, thinking, prompt cache.

import { parseEnvText, patchEnvText } from "./env"
import { parseConfigJsonText } from "./config-json"

export const CLAUDE_AUTH_MODES = [
  "official_subscription",
  "custom",
  "model_provider",
] as const
export type ClaudeAuthMode = (typeof CLAUDE_AUTH_MODES)[number]

/**
 * How Claude Code shows its thinking. Claude Code asks the API for
 * `display: "updates"` by default, so a thinking block carries only the notes
 * Claude writes between tool calls; `summarized` adds summaries of the
 * reasoning itself. Display decides what comes back, not what is billed.
 *
 * claude-agent-acp (0.99.0 and later) reads this variable from ITS OWN
 * environment, so it belongs in `env_json`, which is the adapter's launch env.
 * The native settings.json `env` reaches only the Claude Code process the
 * adapter starts, where the variable does nothing. An older adapter ignores it.
 */
const CLAUDE_THINKING_DISPLAY_ENV = "CLAUDE_CODE_THINKING_DISPLAY"
const CLAUDE_THINKING_DISPLAY_SUMMARIZED = "summarized"

/** Whether this agent's env draft asks Claude Code for thinking summaries. */
export function claudeThinkingSummariesEnabled(envText: string): boolean {
  return (
    parseEnvText(envText)[CLAUDE_THINKING_DISPLAY_ENV] ===
    CLAUDE_THINKING_DISPLAY_SUMMARIZED
  )
}

/** Turn thinking summaries on, or remove the key so Claude Code's own default
 *  applies again. */
export function setClaudeThinkingSummaries(
  envText: string,
  enabled: boolean
): string {
  return patchEnvText(envText, {
    [CLAUDE_THINKING_DISPLAY_ENV]: enabled
      ? CLAUDE_THINKING_DISPLAY_SUMMARIZED
      : undefined,
  })
}

export const CLAUDE_MODEL_ENV_KEYS = {
  claudeMainModel: "ANTHROPIC_MODEL",
  claudeReasoningModel: "ANTHROPIC_REASONING_MODEL",
  claudeDefaultHaikuModel: "ANTHROPIC_DEFAULT_HAIKU_MODEL",
  claudeDefaultSonnetModel: "ANTHROPIC_DEFAULT_SONNET_MODEL",
  claudeDefaultOpusModel: "ANTHROPIC_DEFAULT_OPUS_MODEL",
  claudeDefaultFableModel: "ANTHROPIC_DEFAULT_FABLE_MODEL",
  claudeCustomModelOption: "ANTHROPIC_CUSTOM_MODEL_OPTION",
  claudeCustomModelOptionName: "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
  claudeCustomModelOptionDescription:
    "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
} as const

// Claude Code hardening flags surfaced as toggles below the reasoning settings.
// Each maps to a boolean env var in the native config's `env` (on = "1", off =
// "0"). Because Claude Code's own defaults are the opposite of what we want, the
// toggle values are materialized on save (see the config-save handler) so the
// shown default positions are actually applied — not left implicit/absent.
export const CLAUDE_ATTRIBUTION_HEADER_ENV_KEY =
  "CLAUDE_CODE_ATTRIBUTION_HEADER"
export const CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY =
  "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"
export const CLAUDE_ENV_FLAG_ON = "1"
export const CLAUDE_ENV_FLAG_OFF = "0"
// `CLAUDE_CODE_ATTRIBUTION_HEADER` = "send the attribution/billing header" →
// default OFF (don't send). `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` = "disable
// telemetry / redundant pings" → default ON (disabled).
export const CLAUDE_SEND_ATTRIBUTION_HEADER_DEFAULT = false
export const CLAUDE_DISABLE_NONESSENTIAL_TRAFFIC_DEFAULT = true
// Claude Code asks `ANTHROPIC_BASE_URL` for `/v1/models` and adds the ids that
// name Claude or Anthropic to /model. Read as set-or-not: "0" turns it on too.
export const CLAUDE_GATEWAY_DISCOVERY_ENV_KEY =
  "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"

/**
 * Set a Claude Code env flag to an explicit value inside the native config's
 * `env` (creating `env` if needed), preserving all other keys. Used by the
 * hardening toggles and their save-time materialization so the flag is always
 * written explicitly ("1"/"0") rather than left implicit/absent. Pure — shared
 * by the toggle handler, the save path, and tests.
 */
export function setClaudeEnvFlagInConfigText(
  configText: string,
  envKey: string,
  /** `null` removes the key. */
  value: string | null
): { configText: string; recoveredFromInvalid: boolean } {
  const parseResult = parseConfigJsonText(configText)
  const config: Record<string, unknown> = parseResult.error
    ? {}
    : { ...parseResult.config }
  const env =
    typeof config.env === "object" && config.env && !Array.isArray(config.env)
      ? { ...(config.env as Record<string, unknown>) }
      : {}
  if (value === null) {
    delete env[envKey]
  } else {
    env[envKey] = value
  }
  if (Object.keys(env).length === 0) {
    delete config.env
  } else {
    config.env = env
  }
  return {
    configText: JSON.stringify(config, null, 2),
    recoveredFromInvalid: Boolean(parseResult.error),
  }
}

/** Top-level settings.json keys for Claude Code's prompt cache lifetime
 *  (`"5m"` | `"1h"`, Claude Code 2.1.242+): `promptCacheTtl` covers the main
 *  conversation, `subagentPromptCacheTtl` subagents, workflows and background
 *  helpers. Unset means Claude's default lifetime. */
export const CLAUDE_PROMPT_CACHE_TTL_KEY = "promptCacheTtl"
export const CLAUDE_SUBAGENT_PROMPT_CACHE_TTL_KEY = "subagentPromptCacheTtl"
export const CLAUDE_PROMPT_CACHE_TTL_ONE_HOUR = "1h"
export type ClaudePromptCacheTtlKey =
  | typeof CLAUDE_PROMPT_CACHE_TTL_KEY
  | typeof CLAUDE_SUBAGENT_PROMPT_CACHE_TTL_KEY

/** Whether the native config asks for the one-hour cache under `key`. Read
 *  straight off the config text so the switch follows the JSON editor; absent
 *  (or any other value) is off. */
export function claudePromptCacheOneHourEnabled(
  configText: string,
  key: ClaudePromptCacheTtlKey
): boolean {
  const parseResult = parseConfigJsonText(configText)
  if (parseResult.error) return false
  // Exact match: Claude rejects anything but "5m" / "1h", so a padded value
  // must not read as on.
  return parseResult.config[key] === CLAUDE_PROMPT_CACHE_TTL_ONE_HOUR
}

/** On writes `"1h"` under `key`, off removes the key; every other key is kept.
 *  Returns `null` for invalid JSON — rebuilding from `{}` would make the save's
 *  merge diff delete every other key on disk. */
export function setClaudePromptCacheTtlInConfigText(
  configText: string,
  key: ClaudePromptCacheTtlKey,
  enabled: boolean
): string | null {
  const parseResult = parseConfigJsonText(configText)
  if (parseResult.error) return null
  const config: Record<string, unknown> = { ...parseResult.config }
  if (enabled) {
    config[key] = CLAUDE_PROMPT_CACHE_TTL_ONE_HOUR
  } else {
    delete config[key]
  }
  return JSON.stringify(config, null, 2)
}

/**
 * Materialize both Claude hardening toggles into the native config `env` AND the
 * DB env overlay (envText), writing the explicit "1"/"0" per toggle so the shown
 * default positions are actually applied on save. Returns the inputs UNCHANGED
 * when `configText` is invalid JSON — never recover it here, or the caller's
 * merge diff would treat the recovered minimal config as authoritative and
 * delete every other on-disk key. Pure — shared by the save handler and tests.
 */
export function materializeClaudeHardeningFlags(
  configText: string,
  envText: string,
  flags: { sendAttributionHeader: boolean; disableNonessentialTraffic: boolean }
): { configText: string; envText: string } {
  if (parseConfigJsonText(configText).error) {
    return { configText, envText }
  }
  const entries: Array<[string, boolean]> = [
    [CLAUDE_ATTRIBUTION_HEADER_ENV_KEY, flags.sendAttributionHeader],
    [CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY, flags.disableNonessentialTraffic],
  ]
  let nextConfig = configText
  let nextEnv = envText
  for (const [key, on] of entries) {
    const value = on ? CLAUDE_ENV_FLAG_ON : CLAUDE_ENV_FLAG_OFF
    nextConfig = setClaudeEnvFlagInConfigText(nextConfig, key, value).configText
    nextEnv = patchEnvText(nextEnv, { [key]: value })
  }
  return { configText: nextConfig, envText: nextEnv }
}
