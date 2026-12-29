import { type Failure, parseFailure } from "./failure"
import { isRecord, oneOf } from "./guards"

/**
 * A prompt's outcome, graded by delivery evidence for that one operation:
 * `rejected` is proven not consumed; `accepted` is confirmed by evidence
 * specific to it; `admitted` is written or queued, not confirmed yet;
 * `handled` settled locally without the model. Open: an unknown `type` reads
 * as `"unknown"`, which is never resent automatically.
 */
export type DispatchOutcome =
  | { type: "rejected"; failure: Failure }
  | { type: "accepted" }
  | { type: "admitted" }
  | { type: "handled" }
  | { type: "unknown" }

export const DISPATCH_OUTCOME_TYPES = [
  "rejected",
  "accepted",
  "admitted",
  "handled",
  "unknown",
] as const satisfies readonly DispatchOutcome["type"][]

/** `injected`: consumed; `prompt_required`: send it as a prompt instead. */
export type SteerOutcome = "injected" | "prompt_required"

/** The controls a running goal offers. */
export type GoalAction = "pause" | "resume" | "clear"

/** A rejection without a readable failure reads as `"unknown"` too. */
export function parseDispatchOutcome(value: unknown): DispatchOutcome {
  if (!isRecord(value)) return { type: "unknown" }
  const type = oneOf(value.type, DISPATCH_OUTCOME_TYPES, "unknown")
  if (type !== "rejected") return { type }
  const failure = parseFailure(value.failure)
  return failure ? { type, failure } : { type: "unknown" }
}
