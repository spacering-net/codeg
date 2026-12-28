/** How a move continues the conversation: in the session it had
 *  (`resume_in_group`, `transplant`: a copy), or in a new one that holds all
 *  of the conversation (`fresh_with_history`) or the latest of it
 *  (`fresh_with_handoff`), or in an earlier one of the agent's that is told
 *  what happened since (`resume_with_handoff`). */
export type MoveMethod =
  | "resume_in_group"
  | "transplant"
  | "fresh_with_history"
  | "fresh_with_handoff"
  | "resume_with_handoff"

/** Whether the conversation goes on in another native session than the one it
 *  was in, which opens a new segment of the transcript. */
export function opensSegment(method: MoveMethod): boolean {
  return method !== "resume_in_group" && method !== "transplant"
}

/**
 * Why a conversation goes on somewhere else, or in another session:
 * `manual` the user picked it in the menu; `switched` by the rules, `answered`
 * on the card (both with what was the matter); `went_back` the one before can
 * be used again; `source_changed` the same source leads somewhere else now;
 * `history_refused` it couldn't go on with the history as it was; `reopened`
 * the session was opened again (never shown).
 */
export type MoveReason =
  | "manual"
  | "switched"
  | "answered"
  | "went_back"
  | "source_changed"
  | "history_refused"
  | "reopened"
