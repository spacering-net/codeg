import {
  Archive,
  ArchiveRestore,
  Ban,
  CalendarClock,
  CircleCheck,
  Clock,
  GitMerge,
  GitPullRequestArrow,
  Inbox,
  ListX,
  MessageSquareReply,
  TimerOff,
  MessageSquareText,
  Navigation,
  Pencil,
  Play,
  RotateCw,
  Undo2,
  type LucideIcon,
} from "lucide-react"
import {
  canDefer,
  canDeliverToPr,
  deliversIntoOpenPr,
  hasNothingToMerge,
  isDeferred,
  isMergeQueued,
  mustDeliverToPr,
  usesMergeRequests,
} from "./task-acceptance"
import type { ForgeProviderId, WorkTask } from "@/lib/types"

export interface TaskActionItem {
  icon: LucideIcon
  label: string
  /** A sentence on what the action does, for the hover tooltip in place of the
   *  bare label — set where the label alone leaves a first-time user guessing
   *  (see "respond" below). */
  hint?: string
  onClick: () => void
}

/** The per-task callbacks a card or list row wires its actions to. */
export interface TaskActionHandlers {
  onStart: () => void
  onCancel: () => void
  onRetry: () => void
  onRequeue: () => void
  /** Opens the read-only live session viewer (TaskTranscriptDialog). */
  onViewSession: () => void
  onMerge: () => void
  /** Pushes the task to the forge: a new pull request for an issue-sourced
   *  task, back onto its own branch for a pull-request-sourced one — which is
   *  the ONLY acceptance those have (see `mustDeliverToPr`). */
  onDeliverPr: () => void
  /** Withdraws a merge that is waiting in the project's queue (see
   *  `isMergeQueued`) — the task stays in review. */
  onUnqueueMerge: () => void
  /** Takes the merge slot when the task changed nothing (see
   *  `hasNothingToMerge`) — accepts it outright instead. */
  onComplete: () => void
  /** Toggles by `task.archived_at` (archive ⇄ unarchive). */
  onArchive: () => void
  /** Toggles by `isDeferred(task)`: puts a reviewed / failed task aside to
   *  handle later ("以后处理" — it waits under Done), or brings it back. */
  onDefer: () => void
  /** Opens the follow-up dialog ("继续处理") — the step that picks a deferred
   *  reviewed task back up: the agent continues in the same session and the
   *  task returns to running. */
  onFollowUp: () => void
  /** Opens the editor dialog — offered while editable (todo / failed). */
  onEdit: () => void
  /** Opens the schedule dialog — to-do tasks only (plan / re-plan / clear). */
  onSchedule: () => void
  /** Stops waiting for the background work the agent left going when its
   *  turn ended (see `WorkTask.background_wait`) and settles the task now. */
  onStopBackgroundWait: () => void
  /** Opens the guide dialog ("引导"): more information or a correction for
   *  the running agent, sent into its live session — no cancel needed. */
  onGuide: () => void
}

type ActionLabelKey =
  | "actionStart"
  | "actionCancel"
  | "actionCancelTask"
  | "actionRespond"
  | "actionRespondHint"
  | "actionRetry"
  | "actionRequeue"
  | "actionViewSession"
  | "actionMerge"
  | "actionDeliverPrBack"
  | "actionDeliverPrBackMr"
  | "actionDeliverPr"
  | "actionDeliverPrMr"
  | "actionDeliverPrUpdate"
  | "actionDeliverPrUpdateMr"
  | "actionUnqueueMerge"
  | "actionComplete"
  | "actionArchive"
  | "actionUnarchive"
  | "actionDefer"
  | "actionUndefer"
  | "actionFollowUp"
  | "actionEdit"
  | "actionSchedule"
  | "actionStopBackgroundWait"
  | "actionStopBackgroundWaitHint"
  | "actionGuide"
  | "actionGuideHint"

/**
 * The action set a task offers, shared by the board card and the list row so
 * the two can never drift: exactly one filled primary per status on the left,
 * and the secondaries (edit / archive) on the right, always ending in "查看会话"
 * when a session exists — unless the primary already opens it ("去回应" on a
 * task awaiting input). The full set — with labels — lives in the detail
 * sheet. `merging` has no primary: it cannot be canceled.
 *
 * "以后处理" (handle later) is the attention column's way out without a
 * decision: a reviewed or failed task can be put aside (see `canDefer`) and
 * waits under Done. There, a deferred reviewed task leads with "继续处理" — the
 * follow-up that starts its next run — and a deferred failed one keeps its
 * retry; both offer the way back to "needs you" in place of "handle later".
 *
 * A reviewed task whose primary is "merge" also gets a `companion` beside it:
 * the other way to accept it, delivering it as a pull request ("创建 PR", or
 * "更新 PR" into the one an earlier delivery opened). `folderProvider` — the
 * project's forge, when known — only words it as a merge request on GitLab.
 */
export function buildTaskActions(
  task: WorkTask,
  t: (key: ActionLabelKey) => string,
  handlers: TaskActionHandlers,
  folderProvider?: ForgeProviderId | null
): {
  primary: TaskActionItem | null
  companion: TaskActionItem | null
  secondaries: TaskActionItem[]
} {
  const secondaries: TaskActionItem[] = []
  let primary: TaskActionItem | null = null
  let companion: TaskActionItem | null = null
  let primaryOpensSession = false
  // An archived task offers exactly one way back — and still the session
  // viewer appended below, which is what archiving is usually for.
  if (task.archived_at != null) {
    primary = {
      icon: ArchiveRestore,
      label: t("actionUnarchive"),
      onClick: handlers.onArchive,
    }
  } else {
    switch (task.status) {
      case "todo":
        primary = {
          icon: Play,
          label: t("actionStart"),
          onClick: handlers.onStart,
        }
        secondaries.push({
          icon: Pencil,
          label: t("actionEdit"),
          onClick: handlers.onEdit,
        })
        // "Start" and "start later" are the same decision — the plan lives
        // next to the button that skips it.
        secondaries.push({
          icon: CalendarClock,
          label: t("actionSchedule"),
          onClick: handlers.onSchedule,
        })
        break
      case "queued":
      case "preparing":
      case "running":
      case "awaiting_input": {
        // The agent is parked on a permission, a question or a plan approval,
        // and the session viewer is where all three are answered (pinned
        // above its transcript; a sub-agent's is badged on its card there). So
        // the way forward leads, and stopping the task becomes the escape
        // hatch. A lone filled "cancel" read as the only thing to do — the
        // one thing a first-time user should not do here. The session is
        // always there in practice: the engine flips to this status only from
        // `running`, which binds the conversation.
        //
        // A live agent takes guidance into its own session — the correction
        // that used to mean stopping the task and re-queueing it with a note.
        // Not before it runs: a queued / preparing task has no session yet.
        const guide: TaskActionItem | null =
          task.status === "running" || task.status === "awaiting_input"
            ? {
                icon: Navigation,
                label: t("actionGuide"),
                hint: t("actionGuideHint"),
                onClick: handlers.onGuide,
              }
            : null
        if (task.status === "awaiting_input" && task.conversation_id != null) {
          primary = {
            icon: MessageSquareReply,
            label: t("actionRespond"),
            hint: t("actionRespondHint"),
            onClick: handlers.onViewSession,
          }
          if (guide) secondaries.push(guide)
          // Spelled out: beside "respond", a bare "cancel" reads as
          // dismissing the request rather than stopping the task.
          secondaries.push({
            icon: Ban,
            label: t("actionCancelTask"),
            onClick: handlers.onCancel,
          })
          // The primary IS the session viewer — no second button for it.
          primaryOpensSession = true
          break
        }
        primary = {
          icon: Ban,
          label: t("actionCancel"),
          onClick: handlers.onCancel,
        }
        if (guide) secondaries.push(guide)
        break
      }
      case "review":
        if (isMergeQueued(task)) {
          // Already accepted — it is waiting for the project's merge slot, and
          // the only decision left is to take it back out of the queue. Like
          // `merging`, there is no primary: nothing here needs a filled button.
          secondaries.push({
            icon: ListX,
            label: t("actionUnqueueMerge"),
            onClick: handlers.onUnqueueMerge,
          })
          break
        }
        // Put aside to handle later: picking it back up is what this card is
        // for now, so the follow-up leads — straight from Done to a running
        // agent. The acceptances wait in the drawer, or in "needs you" once
        // the task is moved back there.
        if (isDeferred(task)) {
          primary = {
            icon: Undo2,
            label: t("actionFollowUp"),
            onClick: handlers.onFollowUp,
          }
          secondaries.push(deferToggle(task, t, handlers))
          break
        }
        // Nothing was changed ⟹ nothing to merge: offer the acceptance that
        // actually applies. A task that came from a pull request has its own
        // one — its work goes back to that pull request, never onto the local
        // base.
        if (hasNothingToMerge(task)) {
          primary = {
            icon: CircleCheck,
            label: t("actionComplete"),
            onClick: handlers.onComplete,
          }
        } else if (mustDeliverToPr(task)) {
          primary = {
            icon: GitPullRequestArrow,
            label: t(
              usesMergeRequests(task)
                ? "actionDeliverPrBackMr"
                : "actionDeliverPrBack"
            ),
            onClick: handlers.onDeliverPr,
          }
        } else {
          primary = {
            icon: GitMerge,
            label: t("actionMerge"),
            onClick: handlers.onMerge,
          }
          if (canDeliverToPr(task)) {
            const mr = usesMergeRequests(task, folderProvider)
            companion = {
              icon: GitPullRequestArrow,
              label: t(
                deliversIntoOpenPr(task)
                  ? mr
                    ? "actionDeliverPrUpdateMr"
                    : "actionDeliverPrUpdate"
                  : mr
                    ? "actionDeliverPrMr"
                    : "actionDeliverPr"
              ),
              onClick: handlers.onDeliverPr,
            }
          }
        }
        if (canDefer(task)) secondaries.push(deferToggle(task, t, handlers))
        break
      case "merging":
        break
      case "failed":
        primary = {
          icon: RotateCw,
          label: t("actionRetry"),
          onClick: handlers.onRetry,
        }
        secondaries.push({
          icon: Pencil,
          label: t("actionEdit"),
          onClick: handlers.onEdit,
        })
        // Deferred or not, a failed task picks back up the same way (retry);
        // only the way out of / back into "needs you" swaps.
        if (canDefer(task) || isDeferred(task)) {
          secondaries.push(deferToggle(task, t, handlers))
        }
        secondaries.push({
          icon: Archive,
          label: t("actionArchive"),
          onClick: handlers.onArchive,
        })
        break
      case "done":
        primary = {
          icon: Archive,
          label: t("actionArchive"),
          onClick: handlers.onArchive,
        }
        break
      case "canceled":
        primary = {
          icon: RotateCw,
          label: t("actionRequeue"),
          onClick: handlers.onRequeue,
        }
        secondaries.push({
          icon: Archive,
          label: t("actionArchive"),
          onClick: handlers.onArchive,
        })
        break
    }
  }
  // A turn held open for its background work (live statuses only — the wait
  // ends with the generation): the way out when what it waits for never
  // finishes on its own, a dev server say.
  if (task.archived_at == null && task.background_wait) {
    secondaries.push({
      icon: TimerOff,
      label: t("actionStopBackgroundWait"),
      hint: t("actionStopBackgroundWaitHint"),
      onClick: handlers.onStopBackgroundWait,
    })
  }
  // The session viewer is offered in every status once a session exists (live
  // ones stream it in real time) and always sorts last, anchoring the corner.
  if (task.conversation_id != null && !primaryOpensSession) {
    secondaries.push({
      icon: MessageSquareText,
      label: t("actionViewSession"),
      onClick: handlers.onViewSession,
    })
  }
  return { primary, companion, secondaries }
}

/** "以后处理", or — on a task already put aside — the way back to "needs you". */
function deferToggle(
  task: WorkTask,
  t: (key: ActionLabelKey) => string,
  handlers: TaskActionHandlers
): TaskActionItem {
  return isDeferred(task)
    ? { icon: Inbox, label: t("actionUndefer"), onClick: handlers.onDefer }
    : { icon: Clock, label: t("actionDefer"), onClick: handlers.onDefer }
}
