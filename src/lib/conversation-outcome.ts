import {
  STATUS_ORDER,
  type ConversationStatus,
  type DbConversationSummary,
} from "@/lib/types"

/** What of a row says how the conversation stands. */
export type OutcomeFields = Pick<
  DbConversationSummary,
  "status" | "turn_failed" | "cut_off_at"
>

/**
 * How a conversation stands: its turn runs, ended well, failed (the agent or
 * its connection did), was interrupted (Codeg went away in the middle of it),
 * or was stopped by the user.
 */
export type ConversationOutcome =
  | "running"
  | "finished"
  | "failed"
  | "interrupted"
  | "stopped"

/**
 * The one outcome a row has. The status `cancelled` stands for the last three.
 * The other two fields tell them apart and say nothing beside another status:
 * `cut_off_at` with `pending_review` is about work that was lost behind a turn
 * that had ended. A turn that failed and lost such work failed.
 */
export function conversationOutcome(row: OutcomeFields): ConversationOutcome {
  if (row.status === "in_progress") return "running"
  if (row.status !== "cancelled") return "finished"
  if (row.turn_failed) return "failed"
  return row.cut_off_at != null ? "interrupted" : "stopped"
}

/**
 * A listed row once a status is told for it. How its last turn ended goes with
 * the status it had: the row that says a turn failed comes ahead of its status,
 * which then changes nothing.
 */
export function withStatus(
  row: DbConversationSummary,
  status: string
): DbConversationSummary {
  return row.status === status ? row : { ...row, status, turn_failed: false }
}

/** The words for how a conversation stands: keys of `Folder.statusLabels`. */
export type StatusLabelKey = ConversationStatus | "failed" | "interrupted"

/** A row's status in words, `cancelled` told apart as above. A status this
 *  build doesn't know is shown as it came. */
export function conversationStatusLabel(
  row: OutcomeFields,
  word: (key: StatusLabelKey) => string
): string {
  const outcome = conversationOutcome(row)
  if (outcome === "failed" || outcome === "interrupted") return word(outcome)
  const status = STATUS_ORDER.find((known) => known === row.status)
  return status ? word(status) : row.status
}
