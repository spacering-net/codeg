import type { WorkTask } from "@/lib/types"
import { isMergeQueued } from "./task-acceptance"

/**
 * What the guide box ("引导") does with what is typed in it, read from the LIVE
 * task. The box is opened on a running task, but the task moves on while the
 * user writes — the turn ends, the run is canceled, re-queued, merged — and
 * what was typed must never be lost to that. So the box stays, says what
 * happened, and sends the text the way the task now takes it:
 *
 * - `guide` — into the running agent's session (`workTaskGuide`);
 * - `otherRun` — a NEW run is going: the text was written for the last one,
 *   so it goes to this one only once the user confirms;
 * - `starting` — a run is being set up: nothing to send to yet;
 * - `note` — re-queued and waiting to run: a note for the next run;
 * - `followUp` — in review: a follow-up ("继续处理") with its scenario;
 * - `mergeQueued` — accepted and queued to merge: taken out of the queue
 *   first;
 * - `merging` — landing: nothing to send to;
 * - `retry` / `requeue` — failed / canceled: the restart's note;
 * - `done` / `archived` / `gone` (no longer on the board: deleted, or out of
 *   view) — nothing takes it any more; the text can be copied.
 */
export type GuideMode =
  | "guide"
  | "otherRun"
  | "starting"
  | "note"
  | "followUp"
  | "mergeQueued"
  | "merging"
  | "retry"
  | "requeue"
  | "done"
  | "archived"
  | "gone"

/**
 * `pinnedRun` is the run the text is being written for: the one the box was
 * opened on or last guided, or `null` once the user sent the text another way
 * (a follow-up, a restart) — the run that starts from it is theirs.
 */
export function guideMode(
  task: WorkTask,
  pinnedRun: number | null,
  gone = false
): GuideMode {
  if (gone) return "gone"
  if (task.archived_at != null) return "archived"
  switch (task.status) {
    case "running":
    case "awaiting_input":
      return pinnedRun == null || pinnedRun === task.run_seq
        ? "guide"
        : "otherRun"
    case "preparing":
      return "starting"
    case "todo":
    case "queued":
      return "note"
    case "review":
      return isMergeQueued(task) ? "mergeQueued" : "followUp"
    case "merging":
      return "merging"
    case "failed":
      return "retry"
    case "canceled":
      return "requeue"
    case "done":
      return "done"
  }
}

/** Whether the box can send in this mode at all. */
export function guideModeSends(mode: GuideMode): boolean {
  return (
    mode === "guide" ||
    mode === "otherRun" ||
    mode === "note" ||
    mode === "followUp" ||
    mode === "retry" ||
    mode === "requeue"
  )
}
