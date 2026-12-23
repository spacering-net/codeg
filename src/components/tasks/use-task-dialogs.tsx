"use client"

import { useCallback, useMemo, useState, type ReactNode } from "react"
import { toast } from "sonner"
import {
  workTaskArchive,
  workTaskCreate,
  workTaskDefer,
  workTaskMergeUnqueue,
  workTaskStart,
  workTaskStopBackgroundWait,
  workTaskUpdate,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { WorkTask, WorkTaskDraft } from "@/lib/types"
import {
  hasNothingToMerge,
  isAnotherTaskMerging,
  isDeferred,
  isMergeQueued,
} from "./task-acceptance"
import type { TaskActionHandlers } from "./task-actions"
import { TaskCancelDialog } from "./task-cancel-dialog"
import { TaskCompleteDialog } from "./task-complete-dialog"
import { TaskDeliverPrDialog } from "./task-deliver-pr-dialog"
import { TaskDetailSheet } from "./task-detail-sheet"
import {
  TaskEditorDialog,
  type TaskEditorSubmitFlags,
} from "./task-editor-dialog"
import { TaskFollowUpDialog } from "./task-follow-up-dialog"
import { TaskGuideDialog } from "./task-guide-dialog"
import { TaskMergeDialog } from "./task-merge-dialog"
import { TaskRestartDialog, type TaskRestartKind } from "./task-restart-dialog"
import { TaskScheduleDialog } from "./task-schedule-dialog"
import { TaskTranscriptDialog } from "./task-transcript-dialog"

interface UseTaskDialogsOptions {
  /** Every task the provider holds — the dialogs read their LIVE rows from it,
   *  so a status flip shows in an open sheet. */
  tasks: WorkTask[]
  /** Reads tasks again after acting on them (`useTasksView`). */
  refreshTasks: (ids: readonly number[]) => void
  /** Shows a task the editor just made (`useTasksView`). */
  addTask: (task: WorkTask) => void
  /** folder id → display name, for the detail sheet's location line. */
  folderNames: Map<number, string>
  /** The project a NEW task starts in — the board's folder filter, or the aux
   *  panel's project. */
  defaultFolderId: number | null
  /** A cancel, merge or delivery acts on the run its dialog was opened on
   *  only — one run again since is refused. Off (the board): on the run
   *  there is when it is sent. */
  pinRuns?: boolean
}

export interface TaskDialogs {
  /** Runs a mutation of these tasks, toasts its failure, and reads them again
   *  either way. */
  act: (ids: readonly number[], fn: () => Promise<unknown>) => Promise<void>
  /** One handler set, wired the same way for a board card and a list row. */
  handlersFor: (task: WorkTask) => TaskActionHandlers
  /** Opens the detail sheet on a task. */
  openDetail: (taskId: number) => void
  /** Opens the editor on a new task. */
  openNewTask: () => void
  /** Every dialog and sheet the handlers open — render it once, anywhere. */
  dialogs: ReactNode
}

/**
 * Everything a surface listing work tasks needs to ACT on them: the editor,
 * the detail sheet, and the acceptance / restart / follow-up / schedule /
 * session dialogs its card buttons open, wired to one handler set.
 *
 * Shared by the Tasks page and the aux panel's task tab, so a card does the
 * same thing wherever it is drawn — and a dialog added for one surface cannot
 * be missing from the other. What is page-only stays in the page: the board's
 * drag and its settings dialog. (A task made from a chat message is written in
 * an editor of its own, over the conversation — see `TaskFromMessageHost`.)
 */
export function useTaskDialogs({
  tasks,
  refreshTasks,
  addTask,
  folderNames,
  defaultFolderId,
  pinRuns = false,
}: UseTaskDialogsOptions): TaskDialogs {
  const [editorOpen, setEditorOpen] = useState(false)
  const [editorTask, setEditorTask] = useState<WorkTask | null>(null)
  const [detailTaskId, setDetailTaskId] = useState<number | null>(null)
  // The sheet is keyed by the last task it opened on: opening another task
  // while one is shown (a task focus arriving on an open board) starts a
  // fresh sheet, so the nested session drawer and its connection go with
  // the old task; closing keeps the key, so the sheet still animates out.
  const [detailSheetKey, setDetailSheetKey] = useState<number | null>(null)
  const openDetail = useCallback((taskId: number) => {
    setDetailTaskId(taskId)
    setDetailSheetKey(taskId)
  }, [])
  const [mergeTask, setMergeTask] = useState<WorkTask | null>(null)
  const [mergeOpen, setMergeOpen] = useState(false)
  // The merge dialog's counterpart for a task that changed nothing.
  const [completeTask, setCompleteTask] = useState<WorkTask | null>(null)
  const [completeOpen, setCompleteOpen] = useState(false)
  // The third way to accept: push the branch and open a pull request on the
  // repository the task's issue came from.
  const [deliverTask, setDeliverTask] = useState<WorkTask | null>(null)
  const [deliverOpen, setDeliverOpen] = useState(false)
  // Stopping a task asks why (optional) — from the card and from the drawer.
  const [cancelTask, setCancelTask] = useState<WorkTask | null>(null)
  const [cancelOpen, setCancelOpen] = useState(false)
  // Restarting from a card asks for an optional note; the drawer unfolds its
  // own box in place instead.
  const [restartTask, setRestartTask] = useState<WorkTask | null>(null)
  const [restartKind, setRestartKind] = useState<TaskRestartKind>("retry")
  const [restartOpen, setRestartOpen] = useState(false)
  // "继续处理" from a card (a deferred reviewed task leads with it) — the
  // drawer unfolds its own box instead. The row is captured at the click, like
  // the restart's: the dialog seeds from it once per open.
  const [followUpTask, setFollowUpTask] = useState<WorkTask | null>(null)
  const [followUpOpen, setFollowUpOpen] = useState(false)
  // "引导" from a card — guidance for a running agent. The drawer and the
  // session viewer unfold their own box instead.
  const [guideTask, setGuideTask] = useState<WorkTask | null>(null)
  const [guideOpen, setGuideOpen] = useState(false)
  // Planning a to-do task's start — tracked by id so the dialog reads the live
  // row (a task claimed while it is open no longer accepts a plan).
  const [scheduleTaskId, setScheduleTaskId] = useState<number | null>(null)
  const [scheduleOpen, setScheduleOpen] = useState(false)
  // Read-only live session viewer ("查看会话") — tracked by id so the dialog
  // header's status chip follows the live row (like the detail sheet).
  const [sessionTaskId, setSessionTaskId] = useState<number | null>(null)
  const [sessionOpen, setSessionOpen] = useState(false)

  // The LIVE row behind the open merge dialog — read for its queue state only.
  // The dialog itself keeps the captured `mergeTask`: it re-seeds its form
  // whenever that object changes, and the provider hands out a fresh array on
  // every refetch, so passing the live row would wipe a half-typed commit
  // message the moment any task anywhere changed.
  const mergeLiveTask = useMemo(
    () =>
      mergeTask == null
        ? null
        : (tasks.find((task) => task.id === mergeTask.id) ?? null),
    [tasks, mergeTask]
  )
  // The LIVE row behind the open guide dialog: the box follows the task as it
  // moves on while the user writes (see `GuideMode`) and never re-seeds from
  // the row, so a fresh object per refetch costs it nothing. A row that left
  // the list (deleted, archived out of view) leaves the one captured at the
  // click, marked gone: nothing takes the text any more.
  const guideLiveTask = useMemo(
    () =>
      guideTask == null
        ? null
        : (tasks.find((task) => task.id === guideTask.id) ?? null),
    [tasks, guideTask]
  )
  // Whether the task behind the open complete dialog still has nothing to
  // merge, read off the LIVE row. The dialog keeps the captured `completeTask`
  // for the same reason the merge dialog does (its form re-seeds whenever that
  // object changes — an unchecked "delete the worktree" would come back
  // checked on any refetch); this is the one thing it needs from the live row:
  // once the counters show changes (re-measured after a turn outside the task,
  // or by the refused completion itself), completing is no longer on offer.
  // A row that vanished from the list leaves the dialog to its own devices.
  const completeStillApplies = useMemo(() => {
    if (completeTask == null) return true
    const live = tasks.find((task) => task.id === completeTask.id)
    return live == null || hasNothingToMerge(live)
  }, [tasks, completeTask])
  // The sheet renders the LIVE row from the provider so status flips (e.g.
  // merging → done) update in place while it is open.
  const detailTask = useMemo(
    () => tasks.find((task) => task.id === detailTaskId) ?? null,
    [tasks, detailTaskId]
  )
  const sessionTask = useMemo(
    () => tasks.find((task) => task.id === sessionTaskId) ?? null,
    [tasks, sessionTaskId]
  )
  const scheduleTask = useMemo(
    () => tasks.find((task) => task.id === scheduleTaskId) ?? null,
    [tasks, scheduleTaskId]
  )

  const act = useCallback(
    async (ids: readonly number[], fn: () => Promise<unknown>) => {
      try {
        await fn()
      } catch (e) {
        toast.error(toErrorMessage(e))
      } finally {
        refreshTasks(ids)
      }
    },
    [refreshTasks]
  )

  const openSession = useCallback((task: WorkTask) => {
    if (task.conversation_id == null) return
    setSessionTaskId(task.id)
    setSessionOpen(true)
  }, [])

  const submitEditor = useCallback(
    async (draft: WorkTaskDraft, flags?: TaskEditorSubmitFlags) => {
      if (editorTask) {
        await workTaskUpdate(editorTask.id, draft, flags)
        refreshTasks([editorTask.id])
      } else {
        const task = await workTaskCreate(draft)
        addTask(task)
        refreshTasks([task.id])
      }
      setEditorOpen(false)
    },
    [editorTask, refreshTasks, addTask]
  )

  const openMerge = useCallback((task: WorkTask) => {
    setMergeTask(task)
    setMergeOpen(true)
  }, [])

  const openComplete = useCallback((task: WorkTask) => {
    setCompleteTask(task)
    setCompleteOpen(true)
  }, [])

  const openDeliver = useCallback((task: WorkTask) => {
    setDeliverTask(task)
    setDeliverOpen(true)
  }, [])

  const openCancel = useCallback((task: WorkTask) => {
    setCancelTask(task)
    setCancelOpen(true)
  }, [])

  const openRestart = useCallback((task: WorkTask, kind: TaskRestartKind) => {
    setRestartTask(task)
    setRestartKind(kind)
    setRestartOpen(true)
  }, [])

  const openFollowUp = useCallback((task: WorkTask) => {
    setFollowUpTask(task)
    setFollowUpOpen(true)
  }, [])

  const openGuide = useCallback((task: WorkTask) => {
    setGuideTask(task)
    setGuideOpen(true)
  }, [])

  const openSchedule = useCallback((task: WorkTask) => {
    setScheduleTaskId(task.id)
    setScheduleOpen(true)
  }, [])

  const openEdit = useCallback((task: WorkTask) => {
    setEditorTask(task)
    setEditorOpen(true)
  }, [])

  const openNewTask = useCallback(() => {
    setEditorTask(null)
    setEditorOpen(true)
  }, [])

  const handlersFor = useCallback(
    (task: WorkTask): TaskActionHandlers => ({
      onStart: () => void act([task.id], () => workTaskStart(task.id)),
      onCancel: () => openCancel(task),
      onRetry: () => openRestart(task, "retry"),
      onRequeue: () => openRestart(task, "requeue"),
      onViewSession: () => openSession(task),
      onMerge: () => openMerge(task),
      onDeliverPr: () => openDeliver(task),
      onUnqueueMerge: () =>
        void act([task.id], () => workTaskMergeUnqueue(task.id)),
      onComplete: () => openComplete(task),
      onArchive: () =>
        void act([task.id], () =>
          workTaskArchive(task.id, task.archived_at == null)
        ),
      onDefer: () =>
        void act([task.id], () => workTaskDefer(task.id, !isDeferred(task))),
      onFollowUp: () => openFollowUp(task),
      onEdit: () => openEdit(task),
      onSchedule: () => openSchedule(task),
      onStopBackgroundWait: () =>
        void act([task.id], () => workTaskStopBackgroundWait(task.id)),
      onGuide: () => openGuide(task),
    }),
    [
      act,
      openCancel,
      openComplete,
      openDeliver,
      openEdit,
      openFollowUp,
      openGuide,
      openMerge,
      openRestart,
      openSchedule,
      openSession,
    ]
  )

  const dialogs = (
    <>
      <TaskEditorDialog
        open={editorOpen}
        onOpenChange={setEditorOpen}
        task={editorTask}
        defaultFolderId={defaultFolderId}
        onSubmit={submitEditor}
      />
      <TaskDetailSheet
        key={detailSheetKey ?? undefined}
        open={detailTaskId != null}
        onOpenChange={(o) => {
          if (!o) setDetailTaskId(null)
        }}
        task={detailTask}
        folderName={
          detailTask ? (folderNames.get(detailTask.folder_id) ?? null) : null
        }
        onMerge={openMerge}
        onComplete={openComplete}
        onDeliverPr={openDeliver}
        onCancel={openCancel}
        onEdit={openEdit}
        onSchedule={openSchedule}
      />
      {/* The queue state comes from the live row (a merge that starts while
          the dialog is open turns "merge" into "queue"), the form from the
          captured one — see `mergeLiveTask`. */}
      <TaskMergeDialog
        open={mergeOpen}
        onOpenChange={setMergeOpen}
        task={mergeTask}
        anotherMerging={
          mergeTask != null && isAnotherTaskMerging(tasks, mergeTask)
        }
        alreadyQueued={mergeLiveTask != null && isMergeQueued(mergeLiveTask)}
        expectRunSeq={pinRuns ? mergeTask?.run_seq : undefined}
      />
      <TaskCompleteDialog
        open={completeOpen}
        onOpenChange={setCompleteOpen}
        task={completeTask}
        stillApplies={completeStillApplies}
      />
      <TaskDeliverPrDialog
        open={deliverOpen}
        onOpenChange={setDeliverOpen}
        task={deliverTask}
        expectRunSeq={pinRuns ? deliverTask?.run_seq : undefined}
      />
      {/* Rendered after the sheet, like the transcript viewer: both portal to
          body and the later mount stacks above, so a cancel / restart asked
          for from inside the drawer lands on top of it. */}
      <TaskCancelDialog
        open={cancelOpen}
        onOpenChange={setCancelOpen}
        task={cancelTask}
        expectRunSeq={pinRuns ? cancelTask?.run_seq : undefined}
      />
      <TaskRestartDialog
        open={restartOpen}
        onOpenChange={setRestartOpen}
        task={restartTask}
        kind={restartKind}
      />
      <TaskFollowUpDialog
        open={followUpOpen}
        onOpenChange={setFollowUpOpen}
        task={followUpTask}
      />
      <TaskGuideDialog
        open={guideOpen}
        onOpenChange={setGuideOpen}
        task={guideLiveTask ?? guideTask}
        gone={guideTask != null && guideLiveTask == null}
      />
      <TaskScheduleDialog
        open={scheduleOpen && scheduleTask != null}
        onOpenChange={setScheduleOpen}
        task={scheduleTask}
      />
      {/* The BOARD's session viewer — the card's "查看会话", opened with no
          detail sheet in play. The sheet's own copy of this viewer lives
          inside it (see `task-detail-sheet.tsx`), because Base UI stacks a
          drawer only over an ancestor drawer, never over a sibling. */}
      <TaskTranscriptDialog
        open={sessionOpen && sessionTask != null}
        onOpenChange={setSessionOpen}
        task={sessionTask}
      />
    </>
  )

  return {
    act,
    handlersFor,
    openDetail,
    openNewTask,
    dialogs,
  }
}
