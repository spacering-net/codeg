import type {
  SessionConfigOptionInfo,
  SessionFailureRecord,
  SessionModeStateInfo,
} from "@/lib/types"

export interface AutoHandoffFailureSignal {
  key: string
  category: string | null
  severity: string | null
  message: string
}

const CANCELLATION_PHRASES = [
  "cancelled by user",
  "canceled by user",
  "aborted by user",
  "stopped by user",
  "request cancelled",
  "request canceled",
  "turn cancelled",
  "turn canceled",
  "operation cancelled",
  "operation canceled",
]

const LIMIT_OR_ACCESS_PHRASES = [
  "rate limit",
  "rate_limit",
  "usage limit",
  "quota exceeded",
  "out of quota",
  "quota exhausted",
  "credit balance",
  "out of credits",
  "insufficient_quota",
  "insufficient quota",
  "insufficient credits",
  "spending limit",
  "billing hard limit",
  "monthly limit",
  "weekly limit",
  "5-hour limit",
  "5 hour limit",
  "session limit reached",
  "hit your limit",
  "reached your usage limit",
  "reached the usage limit",
  "too many requests",
  "http 429",
  "status 429",
  "error 429",
  "resource_exhausted",
  "resource exhausted",
  "authentication_error",
  "invalid api key",
  "invalid_api_key",
  "expired oauth",
  "token has expired",
  "token expired",
  "re-authenticate",
  "login required",
  "sign in again",
  "not logged in",
]

function isCancellationText(text: string): boolean {
  const lower = text.toLowerCase()
  return CANCELLATION_PHRASES.some((phrase) => lower.includes(phrase))
}

function matchesLimitOrAccessText(text: string): boolean {
  const lower = text.toLowerCase()
  return LIMIT_OR_ACCESS_PHRASES.some((phrase) => lower.includes(phrase))
}

/**
 * Inspect active AIR session failures (and fallback plain connection errors
 * for non-AIR adapters) to locate a terminal usage-limit or account-access
 * failure eligible for automatic in-place hand-off.
 */
export function findAutoHandoffFailure(
  failures: SessionFailureRecord[],
  connectionError?: string | null,
  connectionErrorLevel?: string | null,
  sessionId?: string | null
): AutoHandoffFailureSignal | null {
  for (let i = failures.length - 1; i >= 0; i--) {
    const failure = failures[i]
    if (failure.resolved || failure.dismissed) continue
    const severity = failure.severity.trim().toLowerCase()
    if (severity === "warning" || severity === "info") continue

    const message = [failure.title, failure.details]
      .filter((part): part is string => Boolean(part && part.trim()))
      .join("\n")
    if (isCancellationText(message)) continue

    const category = failure.category.trim().toLowerCase()
    if (
      category === "limit" ||
      category === "access" ||
      matchesLimitOrAccessText(message)
    ) {
      return {
        key: `failure:${failure.id}:${failure.revision}`,
        category: failure.category,
        severity: failure.severity,
        message,
      }
    }
  }

  const trimmedError = connectionError?.trim()
  if (
    trimmedError &&
    connectionErrorLevel !== "warning" &&
    !isCancellationText(trimmedError) &&
    matchesLimitOrAccessText(trimmedError)
  ) {
    return {
      key: `error:${sessionId ?? "none"}:${trimmedError}`,
      category: null,
      severity: "error",
      message: trimmedError,
    }
  }

  return null
}

/**
 * Snapshot the live connection's active mode and config values (model,
 * reasoning effort, etc.) so same-family account switches keep them intact.
 */
export function extractCurrentSelectorPrefs(
  modes: SessionModeStateInfo | null | undefined,
  configOptions: SessionConfigOptionInfo[] | null | undefined
): { modeId: string | null; configValues: Record<string, string> } {
  const configValues: Record<string, string> = {}
  if (configOptions) {
    for (const option of configOptions) {
      if (option.kind.type === "select" && option.kind.current_value) {
        configValues[option.id] = option.kind.current_value
      } else if (option.kind.type === "boolean") {
        configValues[option.id] = String(option.kind.current_value)
      }
    }
  }
  return {
    modeId: modes?.current_mode_id ?? null,
    configValues,
  }
}

/**
 * Format an upcoming reset timestamp (Unix seconds) into a compact label.
 */
export function formatResetTime(
  unixSeconds: number | null | undefined,
  nowMs = Date.now()
): string | null {
  if (unixSeconds == null || !Number.isFinite(unixSeconds)) return null
  const deltaSecs = Math.round(unixSeconds - nowMs / 1000)
  if (deltaSecs <= 60) return "in 1m"
  const totalMins = Math.ceil(deltaSecs / 60)
  if (totalMins < 60) return `in ${totalMins}m`
  const hours = Math.floor(totalMins / 60)
  const mins = totalMins % 60
  if (hours < 24) {
    return mins > 0 ? `in ${hours}h ${mins}m` : `in ${hours}h`
  }
  return new Date(unixSeconds * 1000).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  })
}
