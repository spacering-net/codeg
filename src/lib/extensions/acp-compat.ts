/**
 * The compatibility layer between the extension-aware ACP commands and the
 * callers written before them (plan §11.4 "CP0 does not change behavior";
 * `contract-draft/acp-callers-P.md`, `acp-callers-L.md`).
 *
 * The backend now answers `acp_prompt`, `submit_session_feedback`,
 * `acp_respond_permission` and `personal_agent_respond_permission` with an
 * outcome instead of `null` / a bare value. These functions turn an outcome
 * back into exactly what the old callers expect — the same return value, or
 * the same rejection they already handle — so none of them changes.
 *
 * An answer in the old shape (an older remote codeg-server) is read as the
 * old success, so a newer window keeps working against an older backend.
 *
 * Pure: no transport, no React. `@/lib/api` uses them.
 */

import { TurnBusyError } from "@/lib/turn-busy"
import type {
  FeedbackItem,
  FeedbackSubmitOutcome,
  PermissionSettlement,
  PromptDenial,
  PromptSendOutcome,
} from "@/lib/types"

/** The backend's `NoActiveTurn` text, which `isNoActiveTurnRejection` reads
 *  (`no active turn` substring). A rerouted note is rejected with it, as the
 *  backend itself did before extensions. */
export const NO_ACTIVE_TURN_FEEDBACK_MESSAGE =
  "no active turn to send feedback to"

/**
 * An extension refused a prompt or a note (`denied`). Nothing changed on the
 * backend. `message` is the extension's reason, so callers that show
 * `toErrorMessage(error)` show the reason.
 */
export class PromptDeniedError extends Error {
  readonly reason: string
  /** The refusing extension's instance id, when the backend named it. */
  readonly extension: string | null

  constructor(denial: PromptDenial) {
    super(denial.reason)
    this.name = "PromptDeniedError"
    this.reason = denial.reason
    this.extension = denial.extension ?? null
  }
}

/**
 * A permission answer was refused (`invalidState`): the request is still
 * open and its card must stay. `message` is the backend's reason. Only an
 * extension's answer can be refused, so a person's answer never sees this.
 */
export class PermissionAnswerRefusedError extends Error {
  readonly reason: string

  constructor(reason: string) {
    super(reason)
    this.name = "PermissionAnswerRefusedError"
    this.reason = reason
  }
}

function kindOf(value: unknown): string | null {
  if (!value || typeof value !== "object") return null
  const kind = (value as { kind?: unknown }).kind
  return typeof kind === "string" ? kind : null
}

/**
 * Read `acp_prompt`'s answer as an outcome. `null` (an older backend) and
 * unknown kinds read as `admitted`: the backend took the prompt.
 */
export function readPromptOutcome(raw: unknown): PromptSendOutcome {
  switch (kindOf(raw)) {
    case "rerouted":
    case "denied":
      return raw as PromptSendOutcome
    case "admitted": {
      const id = (raw as { conversationId?: unknown }).conversationId
      return {
        kind: "admitted",
        conversationId: typeof id === "number" ? id : null,
      }
    }
    default:
      return { kind: "admitted", conversationId: null }
  }
}

/**
 * Read `submit_session_feedback`'s answer as an outcome. A bare
 * `FeedbackItem` (an older backend) reads as `submitted`.
 */
export function readFeedbackOutcome(raw: unknown): FeedbackSubmitOutcome {
  switch (kindOf(raw)) {
    case "submitted":
    case "rerouted":
    case "denied":
      return raw as FeedbackSubmitOutcome
    default:
      return { kind: "submitted", item: raw as FeedbackItem }
  }
}

/**
 * Read a permission answer's result. `null` (an older backend) and unknown
 * kinds read as `settled`: the old answer meant "taken".
 */
export function readPermissionSettlement(raw: unknown): PermissionSettlement {
  switch (kindOf(raw)) {
    case "notFound":
      return { kind: "notFound" }
    case "invalidState": {
      const reason = (raw as { reason?: unknown }).reason
      return {
        kind: "invalidState",
        reason: typeof reason === "string" ? reason : "",
      }
    }
    default:
      return { kind: "settled" }
  }
}

/**
 * `acpPrompt`'s old contract: resolve when the prompt went out, reject
 * otherwise. `admitted` → done; `denied` → {@link PromptDeniedError} (shown
 * like any failed send); `rerouted` (never with the switch off: it replaces
 * `TurnInProgress` only after an extension admitted the prompt) →
 * `TurnBusyError`, the "turn in progress" path, so the composer queues the
 * draft as it does today.
 */
export function admittedOrThrow(outcome: PromptSendOutcome): void {
  switch (outcome.kind) {
    case "admitted":
      return
    case "rerouted":
      // NOT_IMPLEMENTED(X3): queue `outcome.handle` with `outcome.display`
      // and send it later with `promptHandle`, instead of the raw draft.
      throw new TurnBusyError()
    case "denied":
      throw new PromptDeniedError(outcome)
  }
}

/**
 * `submitSessionFeedback`'s old contract: the stored note, or a rejection.
 * `submitted` → its item, unchanged; `rerouted` → the old `NoActiveTurn`
 * rejection (the dialog resends the draft as a prompt, the composer and the
 * queued steer queue it, as before); `denied` → {@link PromptDeniedError}.
 */
export function feedbackItemOrThrow(
  outcome: FeedbackSubmitOutcome
): FeedbackItem {
  switch (outcome.kind) {
    case "submitted":
      return outcome.item
    case "rerouted":
      // NOT_IMPLEMENTED(X3): queue `outcome.handle` (and show
      // `outcome.display`) instead when the switch is on.
      throw new Error(NO_ACTIVE_TURN_FEEDBACK_MESSAGE)
    case "denied":
      throw new PromptDeniedError(outcome)
  }
}

/**
 * The answer a permission card acts on: `settled` and `notFound` clear the
 * card as `null` did before (`notFound`: the request is gone — answered
 * elsewhere, withdrawn or ended — and no event would clear a stale card);
 * `invalidState` → {@link PermissionAnswerRefusedError}, the card stays.
 */
export function settledOrThrow(
  settlement: PermissionSettlement
): PermissionSettlement {
  if (settlement.kind === "invalidState") {
    throw new PermissionAnswerRefusedError(settlement.reason)
  }
  return settlement
}

/**
 * `acpRespondPermission`'s and `personalAgentRespondPermission`'s old
 * contract: when the card may go ({@link settledOrThrow}) resolve with
 * `null`, the value both commands answered before extensions; otherwise
 * throw as {@link settledOrThrow} does. Typed `void`, as the callers always
 * saw it.
 */
export function permissionAnswerOrThrow(
  settlement: PermissionSettlement
): void {
  settledOrThrow(settlement)
  return null as unknown as void
}
