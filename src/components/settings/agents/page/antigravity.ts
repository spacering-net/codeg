// Antigravity CLI: its launch switches, and the two ways of paying for it by
// key that Codeg writes into its variables.

import type { AcpAgentInfo } from "@/lib/types"

import { findVariable, parseConfigJsonText } from "./config-json"
import type { EnvPatch } from "./use-agents"

/** Codeg's own switches, turned into flags of `agy acp` by the launch. */
export const AGY_SKIP_PERMISSIONS = "AGY_DANGEROUSLY_SKIP_PERMISSIONS"
export const AGY_SANDBOX = "AGY_SANDBOX"
export const AGY_DISABLE_TELEMETRY = "AGY_DISABLE_TELEMETRY"

/** Whether calls past the plan's quota are paid with the account's AI credits:
 *  a key of the CLI's own settings.json, which `agy` in the terminal shares. */
export const AGY_USE_CREDITS = "useG1Credits"

/** The method codeg names at the handshake; the CLI doesn't read it. */
const AUTH_METHOD = "AGY_AUTH_METHOD"
const GEMINI_KEY = "GEMINI_API_KEY"
const GOOGLE_KEY = "GOOGLE_API_KEY"
const PROJECT = "GOOGLE_CLOUD_PROJECT"
const LOCATION = "GOOGLE_CLOUD_LOCATION"

type Stored = Pick<AcpAgentInfo, "env" | "config_json">

/** The method of a Google key: a Gemini Developer API key, or Agent Platform
 *  (a key, or a project and location with the machine's own credentials). */
export type AntigravityKeyMethod = "gemini-api-key" | "agent-platform"

/** The Google key method Antigravity's own settings use; `null` when they use
 *  the sign-in. */
export function antigravityKeyMethodOf(
  agent: Stored
): AntigravityKeyMethod | null {
  const method = findVariable(agent.env, AUTH_METHOD)
  return method === "gemini-api-key" || method === "agent-platform"
    ? method
    : null
}

export function antigravityUsesCredits(agent: Stored): boolean {
  const { config } = parseConfigJsonText(agent.config_json ?? "")
  return config[AGY_USE_CREDITS] === true
}

export interface AntigravityKeys {
  method: AntigravityKeyMethod
  geminiKey: string
  googleKey: string
  project: string
  location: string
}

export function antigravityKeysOf(agent: Stored): AntigravityKeys {
  return {
    method: antigravityKeyMethodOf(agent) ?? "gemini-api-key",
    geminiKey: findVariable(agent.env, GEMINI_KEY),
    googleKey: findVariable(agent.env, GOOGLE_KEY),
    project: findVariable(agent.env, PROJECT),
    location: findVariable(agent.env, LOCATION),
  }
}

/** What the CLI would refuse to start without. */
export function antigravityKeysMissing(
  form: AntigravityKeys
): "missingGeminiApiKey" | "missingAgentPlatformConfig" | null {
  if (form.method === "gemini-api-key") {
    return form.geminiKey.trim() ? null : "missingGeminiApiKey"
  }
  return form.googleKey.trim() || (form.project.trim() && form.location.trim())
    ? null
    : "missingAgentPlatformConfig"
}

/**
 * Only what the chosen method reads is kept: a key left over from the other
 * one would sign the user in as something they didn't pick. A Google API key
 * makes the CLI ignore the project and location, so they go with it.
 */
export function antigravityKeysChange(form: AntigravityKeys): EnvPatch {
  const gemini = form.method === "gemini-api-key"
  const byProject = !gemini && !form.googleKey.trim()
  return {
    [AUTH_METHOD]: form.method,
    [GEMINI_KEY]: gemini ? form.geminiKey : null,
    [GOOGLE_KEY]: gemini ? null : form.googleKey,
    [PROJECT]: byProject ? form.project : null,
    [LOCATION]: byProject ? form.location : null,
  }
}

/** Back to the CLI's Google sign-in. */
export const ANTIGRAVITY_KEYS_REMOVED: EnvPatch = {
  [AUTH_METHOD]: null,
  [GEMINI_KEY]: null,
  [GOOGLE_KEY]: null,
  [PROJECT]: null,
  [LOCATION]: null,
}
