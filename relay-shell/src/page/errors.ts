/**
 * What the Shell tells the user when pairing or connecting fails, and how
 * long it waits before trying again (pure helpers).
 */

export type ShellErrorKind =
  | "unknown_device"
  | "host_offline"
  | "unreachable"
  /** The computer is online but over a connection or device limit. */
  | "over_limit"
  /** The relay slows down connections from this network for a while. */
  | "rate_limited"
  | "denied"
  | "timeout"
  | "expired"
  | "superseded"
  | "gate_rejected"
  | "interrupted"
  | "bad_link"
  | "protocol"
  | "unsupported"
  /** The browser lacks WebCrypto X25519 or Ed25519. */
  | "outdated"
  /** A pairing link for another computer than the page address names. */
  | "wrong_host"
  /** The computer could not prove it is the one the link names. */
  | "host_identity"

/** The `code` of a `PairingError`/`ResumeError` (or anything shaped so). */
export function errorCode(err: unknown): string | null {
  if (typeof err !== "object" || err === null) return null
  const code = (err as { code?: unknown }).code
  return typeof code === "string" ? code : null
}

/**
 * Pairing failures. Once the verification code was shown the Host had
 * accepted the connection, so losing it before `pair.ok` means the pairing
 * was interrupted (the Host voids the approval) rather than that the
 * computer cannot be reached.
 */
export function pairingErrorKind(
  code: string | null,
  sasShown: boolean
): ShellErrorKind {
  switch (code) {
    case "superseded":
    case "denied":
    case "timeout":
    case "expired":
    case "gate_rejected":
    case "host_identity":
    case "over_limit":
    case "rate_limited":
      return code
    case "host_offline":
      return sasShown ? "interrupted" : "host_offline"
    case "protocol":
      return sasShown ? "interrupted" : "protocol"
    default:
      return sasShown ? "interrupted" : "unreachable"
  }
}

/**
 * Resume failures. `unknown_device` covers the relay's gate refusing the
 * device as well as the Host's `auth.fail`: the gate sits in front of the
 * Host and cannot say more, and the user's remedy is the same.
 */
export function resumeErrorKind(code: string | null): ShellErrorKind {
  switch (code) {
    case "unknown_device":
    case "host_offline":
    case "over_limit":
    case "rate_limited":
    case "protocol":
      return code
    default:
      return "unreachable"
  }
}

/** Failures that go away by themselves; the Shell keeps retrying. */
export function isTransient(kind: ShellErrorKind): boolean {
  return (
    kind === "host_offline" ||
    kind === "unreachable" ||
    kind === "over_limit" ||
    kind === "rate_limited"
  )
}

const BACKOFF_BASE_MS = 1_000
const BACKOFF_MAX_MS = 30_000
/** Over a limit: a slot frees up when another tab or device lets go, and
 *  every attempt counts against the relay's rate limit. */
const SLOW_BACKOFF_BASE_MS = 15_000
const SLOW_BACKOFF_MAX_MS = 120_000

/**
 * Delay before reconnect attempt `attempt` (0-based): 1 s doubling up to
 * 30 s, ±20 % jitter so many devices of one Host do not retry in step.
 * After a limit (`over_limit`, `rate_limited`) 15 s doubling up to 2 min.
 */
export function backoffDelay(
  attempt: number,
  random: () => number = Math.random,
  kind: ShellErrorKind | null = null
): number {
  const slow = kind === "over_limit" || kind === "rate_limited"
  const first = slow ? SLOW_BACKOFF_BASE_MS : BACKOFF_BASE_MS
  const max = slow ? SLOW_BACKOFF_MAX_MS : BACKOFF_MAX_MS
  const exp = Math.min(Math.max(attempt, 0), 5)
  const base = Math.min(max, first * 2 ** exp)
  return Math.round(base * (0.8 + 0.4 * random()))
}

/**
 * The `retryCapMs` of a `ResumeError`: an upper bound for the next delay
 * while a computer that just dropped is probably moving to another relay.
 * Null when the usual backoff applies.
 */
export function retryCap(err: unknown): number | null {
  if (typeof err !== "object" || err === null) return null
  const cap = (err as { retryCapMs?: unknown }).retryCapMs
  if (typeof cap !== "number" || !Number.isFinite(cap) || cap < 0) return null
  return cap
}
