import { isRecord, oneOf } from "./guards"

/** One option of the catalog: a selector or a toggle. */
export type ConfigOption = ConfigOptionCommon & OptionKind

interface ConfigOptionCommon {
  id: string
  name: string
  description?: string
  category: OptionCategory
  /** When a change takes effect. */
  apply: OptionApply
  /** The choice the agent recommends (the "Recommended" chip). */
  recommended?: string
  /** A change asked for that hasn't taken effect yet. */
  pending?: PendingValue
  value_source: ValueSource
  /** Why the option can't be changed right now. */
  disabled_reason?: DisabledReason
  /** Thought levels: the levels each model choice allows, by its `value`. */
  model_levels?: Record<string, string[]>
}

/** Open: unknown reads as `"other"`. */
export const OPTION_CATEGORIES = [
  "mode",
  "model",
  "thought_level",
  "model_config",
  "speed",
  "other",
] as const
export type OptionCategory = (typeof OPTION_CATEGORIES)[number]

export type OptionKind =
  | { type: "select"; value?: string; choices: ConfigChoice[] }
  | { type: "boolean"; value: boolean }

export interface ConfigChoice {
  value: string
  name: string
  description?: string
  /** Model choices: the resolved model id; absent for an unresolved alias. */
  model_id?: string
  /** Model choices: the context capacity in tokens. */
  context_window?: number
}

export type OptionApply = "live" | "idle_only" | "new_session"

/** A select choice's `value` or a toggle's state. */
export type OptionValue = boolean | string

export interface PendingValue {
  value: OptionValue
  wait: "turn" | "background" | "restarting"
}

/** Where the current value comes from. Open: unknown reads as `"unknown"`. */
export const VALUE_SOURCES = [
  "applied",
  "dispatched",
  "reported",
  "default",
  "unknown",
] as const
export type ValueSource = (typeof VALUE_SOURCES)[number]

/** Open: unknown reads as `"other"`. */
export const DISABLED_REASONS = [
  "available_after_session_start",
  "set_when_session_starts",
  "models_loading",
  "sign_in_for_models",
  "other",
] as const
export type DisabledReason = (typeof DISABLED_REASONS)[number]

/** The agent's answer to one `set_option`, by what it proves. */
export type SetterOutcome =
  | { type: "confirmed"; current: OptionValue }
  | { type: "accepted" }
  | { type: "not_executed" }
  | { type: "refused"; message: string }

/** An option to apply when a session opens. */
export interface InitialOption {
  id: string
  value: OptionValue
}

export interface InitialOptionResult {
  id: string
  outcome: "confirmed" | "not_executed"
}

/** An option with its open tags normalized; `null` when it isn't one. */
export function parseConfigOption(value: unknown): ConfigOption | null {
  if (!isRecord(value) || typeof value.id !== "string") return null
  const option = value as unknown as ConfigOption
  const next: ConfigOption = {
    ...option,
    category: oneOf(option.category, OPTION_CATEGORIES, "other"),
    value_source: oneOf(option.value_source, VALUE_SOURCES, "unknown"),
  }
  const reason = option.disabled_reason
  if (reason !== undefined) {
    next.disabled_reason = oneOf(reason, DISABLED_REASONS, "other")
  }
  return next
}
