import { isRecord, oneOf } from "./guards"
import type { TurnId } from "./ids"
import type { AgentInstanceId } from "./instance"

/** How a move continues the conversation. */
export type MoveMethod = "resume_in_group" | "transplant" | "fresh_with_handoff"

export type MoveReason =
  | "manual"
  | "usage_limit_auto"
  | "usage_limit_manual"
  | "instance_removed"

/** Who waits on a move: a person can be asked, an unattended run can't. */
export type MoveActor = "interactive" | "unattended"

/** `plan_move`'s answer. Open: an unknown `type` reads as `"unknown"`. */
export type MovePlan =
  | { type: "refuse"; reason: RefuseReason }
  | { type: "resume_in_group" }
  | { type: "transplant" }
  | { type: "fresh_with_handoff"; why: HandoffReason }
  | { type: "unknown" }

export const MOVE_PLAN_TYPES = [
  "refuse",
  "resume_in_group",
  "transplant",
  "fresh_with_handoff",
  "unknown",
] as const satisfies readonly MovePlan["type"][]

/** Open: an unknown `type` reads as `"other"`. */
export type RefuseReason =
  | { type: "ineligible"; reason: Ineligible }
  | { type: "target_not_ready" }
  | { type: "different_kind" }
  | { type: "codeg_transcript" }
  | { type: "same_instance" }
  | { type: "other" }

export const REFUSE_REASON_TYPES = [
  "ineligible",
  "target_not_ready",
  "different_kind",
  "codeg_transcript",
  "same_instance",
  "other",
] as const satisfies readonly RefuseReason["type"][]

/** `move_eligibility`'s refusal. Open: an unknown `type` reads as `"other"`. */
export type Ineligible =
  | { type: "turn_running" }
  | { type: "pending_requests" }
  | { type: "background_work"; tasks: string[] }
  | { type: "delegated_child" }
  | { type: "pinned" }
  | { type: "archived" }
  | { type: "other" }

export const INELIGIBLE_TYPES = [
  "turn_running",
  "pending_requests",
  "background_work",
  "delegated_child",
  "pinned",
  "archived",
  "other",
] as const satisfies readonly Ineligible["type"][]

/** Why a plan starts fresh. Open: unknown reads as `"other"`. */
export const HANDOFF_REASONS = [
  "provider_mismatch",
  "destination_differs",
  "history_unreadable",
  "other",
] as const
export type HandoffReason = (typeof HANDOFF_REASONS)[number]

/** What a move's planning read. */
export interface MoveFacts {
  same_history_group?: boolean
  provider_matches?: boolean
  session_written_by?: string
  target_version?: string
  destination_files?: DestinationFile[]
  target_ready?: boolean
  native_file_changed?: boolean
}

export interface DestinationFile {
  path: string
  state: "absent" | "identical" | "different"
}

/** The `conversation_switch_instance` command. */
export interface SwitchInstanceRequest {
  conversation_id: number
  instance_id: AgentInstanceId
  action: SwitchAction
}

export type SwitchAction =
  | { type: "move"; stop_background_work?: boolean }
  | { type: "continue_failed_turn"; turn_id: TurnId; attempt: number }
  /** A new session on the account the conversation is on (the
   *  `history_unreadable` notice), while that attempt is its last turn. */
  | { type: "start_fresh"; turn_id: TurnId; attempt: number }

/** What a move did. */
export interface MoveOutcome {
  method: MoveMethod
  /** A manual `fresh_with_handoff` waits for the next send to commit. */
  pending?: boolean
  withdrawn_requests: number
  stopped_tasks?: string[]
}

export type MoveError =
  | { type: "ineligible"; reason: Ineligible }
  | { type: "refused"; reason: RefuseReason }
  | { type: "stale" }
  | { type: "failed"; message: string }

export function parseMovePlan(value: unknown): MovePlan {
  if (!isRecord(value)) return { type: "unknown" }
  const type = oneOf(value.type, MOVE_PLAN_TYPES, "unknown")
  switch (type) {
    case "refuse":
      return { type, reason: parseRefuseReason(value.reason) }
    case "fresh_with_handoff":
      return { type, why: oneOf(value.why, HANDOFF_REASONS, "other") }
    default:
      return { type }
  }
}

export function parseRefuseReason(value: unknown): RefuseReason {
  if (!isRecord(value)) return { type: "other" }
  const type = oneOf(value.type, REFUSE_REASON_TYPES, "other")
  if (type === "ineligible") {
    return { type, reason: parseIneligible(value.reason) }
  }
  return { type }
}

export function parseIneligible(value: unknown): Ineligible {
  if (!isRecord(value)) return { type: "other" }
  const type = oneOf(value.type, INELIGIBLE_TYPES, "other")
  if (type === "background_work") {
    const tasks = Array.isArray(value.tasks) ? value.tasks : []
    return {
      type,
      tasks: tasks.filter((task): task is string => typeof task === "string"),
    }
  }
  return { type }
}

/** A move error with its reasons normalized; `null` when it isn't one. */
export function parseMoveError(value: unknown): MoveError | null {
  if (!isRecord(value)) return null
  switch (value.type) {
    case "ineligible":
      return { type: "ineligible", reason: parseIneligible(value.reason) }
    case "refused":
      return { type: "refused", reason: parseRefuseReason(value.reason) }
    case "stale":
      return { type: "stale" }
    case "failed":
      return typeof value.message === "string"
        ? { type: "failed", message: value.message }
        : null
    default:
      return null
  }
}
