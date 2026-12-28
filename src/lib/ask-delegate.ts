/**
 * What the assistant that dispatched a session answers there for the owner
 * (personal agent 7.3.1): its questions — except those asking for a secret —
 * and its plan approvals. A window does not notify those: one the
 * assistant forwards to the owner (`ask_forwarded`) reaches them as the
 * assistant's own notification (1.13). Everything else (the executor's
 * other permission requests) notifies as always.
 *
 * Pure, so it can be tested alone.
 */

import type { AskDelegate, QuestionSpec } from "./types"

/** Whether a question set goes to the dispatching assistant first: one that
 *  asks for a secret is the owner's. */
export function delegatesQuestion(
  delegate: AskDelegate | null | undefined,
  questions: readonly Pick<QuestionSpec, "is_secret">[]
): boolean {
  return !!delegate?.questions && !questions.some((q) => q.is_secret)
}

/** Whether an extension plan approval (Grok, Cursor) goes to the assistant. */
export function delegatesPlan(
  delegate: AskDelegate | null | undefined
): boolean {
  return !!delegate?.plans
}
