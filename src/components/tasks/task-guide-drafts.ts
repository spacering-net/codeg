/**
 * What was typed in a task's guide box and not sent yet, by task id, with the
 * run it was written for (`pinnedRun`). A box unmounts with its host — a
 * viewer whose session the task let go of, a drawer closed — and the words
 * must survive that: the next box opened for the task starts from them (and
 * from their run, so a run started since still asks first), and the drawer
 * opens its box by itself while one is waiting (`hasGuideDraft`). Text only:
 * an attachment goes with the box.
 */
export const guideDrafts = new Map<
  number,
  { text: string; run: number | null }
>()

/** Whether guidance typed for this task is waiting to be sent. */
export function hasGuideDraft(taskId: number): boolean {
  return (guideDrafts.get(taskId)?.text ?? "").trim().length > 0
}
