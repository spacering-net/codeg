import { isRecord, oneOf } from "./guards"
import type { CredentialBinding, Timestamp } from "./ids"

/** Open: an unknown class reads as `"other"`. */
export const FAILURE_CLASSES = [
  "usage_limit",
  "rate_limited",
  "overloaded",
  "auth",
  "context",
  "transport",
  "request",
  "policy",
  "other",
] as const
export type FailureClass = (typeof FAILURE_CLASSES)[number]

/** One classified failure (`turn.completed`, `error` items, rejections). */
export interface Failure {
  class: FailureClass
  /** The agent's own words, shown as is. */
  message: string
  native_code?: string
  retryable?: boolean
  reset_at?: Timestamp
  /** Present for `usage_limit`. */
  limit?: LimitHit
  /** The instance can't continue this native history. */
  history_incompatible?: boolean
}

export interface LimitHit {
  kind: LimitKind
  scope: LimitScope
  window_id?: string
  credential_binding: CredentialBinding
  provider: string
}

export type LimitKind = "window" | "credits" | "not_entitled"

export type LimitScope =
  | { type: "account" }
  | { type: "model"; model_id: string }

export function parseFailureClass(value: unknown): FailureClass {
  return oneOf(value, FAILURE_CLASSES, "other")
}

/** `failure` with its class normalized. */
export function normalizeFailure(failure: Failure): Failure {
  return { ...failure, class: parseFailureClass(failure.class) }
}

/** A failure with its class normalized; `null` when `value` isn't one. */
export function parseFailure(value: unknown): Failure | null {
  if (!isRecord(value) || typeof value.message !== "string") return null
  return normalizeFailure(value as unknown as Failure)
}
