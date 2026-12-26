// A CLI's settings file as JSON text: parsing it, reading its `env`, and the
// change that turns one text into another.

import { toErrorMessage } from "@/lib/app-error"
import type { AcpAgentInfo } from "@/lib/types"

import { acpText } from "./common"

export type JsonObject = Record<string, unknown>

interface ConfigParseResult {
  config: JsonObject
  error: string | null
}

export function parseConfigJsonText(configText: string): ConfigParseResult {
  const trimmed = configText.trim()
  if (!trimmed) return { config: {}, error: null }

  try {
    const parsed = JSON.parse(trimmed) as unknown
    const config = asObjectRecord(parsed)
    if (!config) {
      return {
        config: {},
        error: acpText(
          "errors.nativeJsonMustBeObject",
          "Native JSON config must be an object"
        ),
      }
    }
    return { config, error: null }
  } catch (err) {
    const message = toErrorMessage(err)
    return {
      config: {},
      error: acpText(
        "errors.nativeJsonInvalid",
        "Native JSON config format error: {message}",
        { message }
      ),
    }
  }
}

export function asObjectRecord(value: unknown): JsonObject | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null
  return value as JsonObject
}

export function envFromConfig(config: JsonObject): Record<string, string> {
  const map: Record<string, string> = {}
  for (const [key, value] of Object.entries(asObjectRecord(config.env) ?? {})) {
    if (typeof value !== "string") continue
    const trimmedKey = key.trim()
    const trimmedValue = value.trim()
    if (!trimmedKey || !trimmedValue) continue
    map[trimmedKey] = trimmedValue
  }
  return map
}

export function pickFirstString(
  source: JsonObject,
  keys: string[]
): string | null {
  for (const key of keys) {
    const value = source[key]
    if (typeof value !== "string") continue
    const trimmed = value.trim()
    if (trimmed) return trimmed
  }
  return null
}

/** The variables of an agent whose settings file has some too: that file's win,
 *  as when the agent is started. */
export function variablesOf(
  agent: Pick<AcpAgentInfo, "env" | "config_json">
): Record<string, string> {
  return {
    ...agent.env,
    ...envFromConfig(parseConfigJsonText(agent.config_json ?? "").config),
  }
}

/** The first of `keys` that has a value. */
export function findVariable(
  env: Record<string, string>,
  ...keys: string[]
): string {
  return pickFirstString(env, keys) ?? ""
}

/**
 * What to write so that a file holding `from` holds `to`: only what differs,
 * `null` for a key to remove (the backend merges it into the file as it is
 * then, so a key another program changed meanwhile is left alone). `null` when
 * nothing differs.
 */
export function configChange(
  from: JsonObject,
  to: JsonObject
): JsonObject | null {
  const change: JsonObject = {}
  for (const key of Object.keys(from)) {
    if (!(key in to)) change[key] = null
  }
  for (const [key, value] of Object.entries(to)) {
    const held = from[key]
    const heldObject = asObjectRecord(held)
    const nextObject = asObjectRecord(value)
    if (heldObject && nextObject) {
      const inner = configChange(heldObject, nextObject)
      if (inner) change[key] = inner
    } else if (
      !(key in from) ||
      JSON.stringify(held) !== JSON.stringify(value)
    ) {
      change[key] = value
    }
  }
  return Object.keys(change).length > 0 ? change : null
}

/** `config` with `change` merged into it, as the backend does. */
export function withConfigChange(
  config: JsonObject,
  change: JsonObject
): JsonObject {
  const next: JsonObject = { ...config }
  for (const [key, value] of Object.entries(change)) {
    if (value === null) {
      delete next[key]
      continue
    }
    const inner = asObjectRecord(value)
    if (!inner) {
      next[key] = value
      continue
    }
    const held = asObjectRecord(next[key])
    const merged = withConfigChange(held ?? {}, inner)
    // Removing from what isn't there leaves it out.
    if (held || Object.keys(merged).length > 0) next[key] = merged
  }
  return next
}
