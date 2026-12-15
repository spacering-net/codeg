/**
 * What the Shell tells the user when pairing or connecting fails, and how
 * long it waits before trying again (pure helpers).
 */

export type ShellErrorKind =
  | "unknown_device"
  | "host_offline"
  | "unreachable"
  | "denied"
  | "timeout"
  | "expired"
  | "superseded"
  | "gate_rejected"
  | "interrupted"
  | "bad_link"
  | "protocol"
  | "unsupported"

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
    case "protocol":
      return code
    default:
      return "unreachable"
  }
}

/** Failures that go away by themselves; the Shell keeps retrying. */
export function isTransient(kind: ShellErrorKind): boolean {
  return kind === "host_offline" || kind === "unreachable"
}

const BACKOFF_BASE_MS = 1_000
const BACKOFF_MAX_MS = 30_000

/**
 * Delay before reconnect attempt `attempt` (0-based): 1 s doubling up to
 * 30 s, ±20 % jitter so many devices of one Host do not retry in step.
 */
export function backoffDelay(
  attempt: number,
  random: () => number = Math.random
): number {
  const exp = Math.min(Math.max(attempt, 0), 5)
  const base = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** exp)
  return Math.round(base * (0.8 + 0.4 * random()))
}
