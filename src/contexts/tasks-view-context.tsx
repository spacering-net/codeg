"use client"

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { workTaskList } from "@/lib/api"
import { notifyDesktop } from "@/lib/desktop-notification"
import { requestWindowAttention } from "@/lib/window-attention"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  loadTasksViewMode,
  saveTasksViewMode,
  type TasksViewMode,
} from "@/lib/tasks-board-filter-storage"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { isDeferred } from "@/components/tasks/task-acceptance"
import type { WorkTask } from "@/lib/types"
import { TaskListSync } from "./tasks-list-sync"

const WORK_TASK_CHANGED_EVENT = "task://changed"

/** What `task://changed` says (Rust `WorkTaskChange`): the task it is about,
 *  or a change to many. */
type WorkTaskChange =
  | { kind: "upsert" | "deleted"; id: number }
  | { kind: "settings"; folder_id: number }
  | { kind: "refresh" }

/** Requests for changed rows under way at once; the ids of further changes
 *  wait and go together in the next. */
const MAX_ROW_REQUESTS = 3

/** A change to one task brings the whole list again too when it was last read
 *  longer ago than this: it is what brings in anything no event names (a
 *  project removed, a worktree deleted from disk). */
const LIST_MAX_AGE_MS = 5 * 60_000

/** Statuses that need the user ("等你处理") — drives the sidebar badge. A task
 *  the user archived or put aside to handle later is not counted, whatever its
 *  status: the badge mirrors the column, not the state machine. */
const ATTENTION_STATUSES = new Set(["awaiting_input", "review", "failed"])

interface TasksViewContextValue {
  tasks: WorkTask[]
  /** Count of tasks waiting on the user — the sidebar badge. */
  attentionCount: number
  /** True until the first fetch settles (success OR failure). Lets the board
   *  tell "still loading" from "genuinely empty" and show a skeleton instead of
   *  flashing the empty state. Never flips back on later refetches — those
   *  update an already-painted board. */
  loading: boolean
  /** Reads the whole list again. It can be megabytes: after a change to
   *  known tasks, `refreshTasks` is the one to call. */
  refetch: () => Promise<void>
  /** Reads these tasks again, and shows them as soon as they come. */
  refreshTasks: (ids: readonly number[]) => void
  /** Shows a task just made, from the answer to making it. */
  addTask: (task: WorkTask) => void
  /** Board ⇄ list. Lifted here rather than owned by TasksPage because the
   *  switch renders in the window-chrome strip (TasksPageTitle) — a different
   *  branch of the tree — while the layout it drives renders in the page. */
  viewMode: TasksViewMode
  setViewMode: (mode: TasksViewMode) => void
  /** Set under a `TasksViewModePin`: the layout is fixed there, so the
   *  board ⇄ list switch has nothing to do. */
  viewModePinned?: boolean
}

const TasksViewContext = createContext<TasksViewContextValue | null>(null)

/**
 * Data layer for the Tasks feature: the full task list + a realtime
 * subscription, kept always-mounted so the sidebar's attention badge stays
 * live. Single source for both the badge and the Tasks route page (the board
 * filters per folder client-side). Mirrors AutomationsViewProvider: the engine
 * runs headless, so `task://changed` nudges are the only way an open board
 * learns a task advanced. A nudge that names a task reads that task alone: the
 * whole list runs to megabytes, which over a phone's connection took longer
 * than the next change took to come (see `TaskListSync`).
 */
/** The board's tasks where a provider is above; `null` elsewhere. */
export function useOptionalTasksView() {
  return useContext(TasksViewContext)
}

export function useTasksView() {
  const ctx = useContext(TasksViewContext)
  if (!ctx) {
    throw new Error("useTasksView must be used within TasksViewProvider")
  }
  return ctx
}

/**
 * Fixes the board's layout for the pages under it without touching the
 * stored pick, which the desktop shares (a phone shows the list: a board's
 * columns are wider than its screen). `mode` null passes the stored pick
 * through. Tasks and their refetch stay the provider's own.
 */
export function TasksViewModePin({
  mode,
  children,
}: {
  mode: TasksViewMode | null
  children: ReactNode
}) {
  const ctx = useTasksView()
  const value = useMemo<TasksViewContextValue>(
    () =>
      mode === null ? ctx : { ...ctx, viewMode: mode, viewModePinned: true },
    [ctx, mode]
  )
  return (
    <TasksViewContext.Provider value={value}>
      {children}
    </TasksViewContext.Provider>
  )
}

export function TasksViewProvider({ children }: { children: ReactNode }) {
  const t = useTranslations("Tasks")
  // Latest-ref so `refetch` stays referentially stable across locale changes
  // (its identity re-subscribes the event channel). Synced in an effect —
  // writing during render trips react-hooks/refs.
  const tRef = useRef(t)
  useEffect(() => {
    tRef.current = t
  }, [t])
  const [tasks, setTasks] = useState<WorkTask[]>([])
  const [loading, setLoading] = useState(true)
  // Restored synchronously from localStorage: the Tasks route mounts only after
  // a client-side route switch (never prerendered), so there is no SSR markup to
  // mismatch — and the page paints in the remembered mode right away.
  const [viewMode, setViewMode] = useState<TasksViewMode>(loadTasksViewMode)
  useEffect(() => {
    saveTasksViewMode(viewMode)
  }, [viewMode])
  const [sync] = useState(() => new TaskListSync())
  const listRequestsRef = useRef(0)
  const listReadAtRef = useRef(0)
  const rowRequestsRef = useRef(0)
  const rowsWantedRef = useRef(new Set<number>())

  const load = useCallback(
    async (ids: readonly number[] | null) => {
      const seq = sync.ask(ids)
      const list = await (ids ? workTaskList(null, ids) : workTaskList(null))
      const { tasks: next, flipped } = sync.apply(seq, ids, list)
      notifyFlips(flipped, tRef.current)
      if (next) setTasks(next)
    },
    [sync]
  )

  const refetch = useCallback(async () => {
    listRequestsRef.current += 1
    try {
      await load(null)
      listReadAtRef.current = Date.now()
      setLoading(false)
    } catch {
      // Keep the list there is rather than blank the board: a later
      // event/refetch recovers.
    } finally {
      listRequestsRef.current -= 1
      // A failed FIRST fetch still ends the loading state (unless another is
      // under way): the board falls back to its empty state rather than
      // pulsing forever.
      if (listRequestsRef.current === 0) setLoading(false)
    }
  }, [load])

  const refreshTasks = useCallback(
    (ids: readonly number[]) => {
      const wanted = rowsWantedRef.current
      for (const id of ids) wanted.add(id)
      const pump = () => {
        while (wanted.size > 0 && rowRequestsRef.current < MAX_ROW_REQUESTS) {
          const batch = [...wanted]
          wanted.clear()
          rowRequestsRef.current += 1
          load(batch)
            // These rows may now be out of date with no further event of
            // their own to come: the next one, of any task, reads them all.
            .catch(() => {
              listReadAtRef.current = 0
            })
            .finally(() => {
              rowRequestsRef.current -= 1
              pump()
            })
        }
      }
      pump()
      if (
        listRequestsRef.current === 0 &&
        Date.now() - listReadAtRef.current > LIST_MAX_AGE_MS
      ) {
        void refetch()
      }
    },
    [load, refetch]
  )

  const addTask = useCallback(
    (task: WorkTask) => {
      const next = sync.add(task)
      if (next) setTasks(next)
    },
    [sync]
  )

  useEffect(() => {
    // Initial fetch + subscribe for backend-pushed nudges. Same
    // subscribe-then-setState idiom as automations-view-context.
    /* eslint-disable react-hooks/set-state-in-effect */
    void refetch()
    let unsub: (() => void) | undefined
    let cancelled = false
    void subscribe<WorkTaskChange | null>(WORK_TASK_CHANGED_EVENT, (change) => {
      if (change && "id" in change) refreshTasks([change.id])
      else void refetch()
    }).then((u: () => void) => {
      if (cancelled) u()
      else unsub = u
    })
    // Events fired while the WS was disconnected are dropped by the
    // broadcaster; refetch on reconnect so a task that settled during the gap
    // doesn't leave the board stale. No-op on desktop IPC.
    const offReconnect = onTransportReconnect(() => {
      void refetch()
    })
    return () => {
      cancelled = true
      unsub?.()
      offReconnect?.()
    }
    /* eslint-enable react-hooks/set-state-in-effect */
  }, [refetch, refreshTasks])

  const attentionCount = useMemo(
    () =>
      tasks.filter(
        (t) =>
          ATTENTION_STATUSES.has(t.status) &&
          t.archived_at == null &&
          !isDeferred(t)
      ).length,
    [tasks]
  )

  const value = useMemo<TasksViewContextValue>(
    () => ({
      tasks,
      attentionCount,
      loading,
      refetch,
      refreshTasks,
      addTask,
      viewMode,
      setViewMode,
    }),
    [tasks, attentionCount, loading, refetch, refreshTasks, addTask, viewMode]
  )

  return (
    <TasksViewContext.Provider value={value}>
      {children}
    </TasksViewContext.Provider>
  )
}

/**
 * System notification — and a taskbar / Dock nudge — when a task flips into
 * review (ready for acceptance) or failed. The engine runs headless, so the
 * statuses `TaskListSync` finds changed are the only sight of the transition; the
 * window-state gates and the user's per-event switches live inside
 * `notifyDesktop` and `requestWindowAttention`.
 */
function notifyFlips(
  flipped: WorkTask[],
  t: (
    key:
      | "notifyReview"
      | "notifyFailed"
      | "notifyReviewRedacted"
      | "notifyFailedRedacted",
    values?: { title: string }
  ) => string
) {
  for (const task of flipped) {
    if (task.status !== "review" && task.status !== "failed") continue
    if (task.archived_at != null) continue
    const folder = useAppWorkspaceStore
      .getState()
      .folders.find((f) => f.id === task.folder_id)
    const folderName = folder ? (folder.alias ?? folder.name) : null
    const title = folderName ? `${folderName} - Codeg` : "Codeg"
    const review = task.status === "review"
    void notifyDesktop("work_task", {
      title,
      body: review
        ? t("notifyReview", { title: task.title })
        : t("notifyFailed", { title: task.title }),
      // The task title is user-authored prose that can name a customer, a
      // ticket or an incident — not something to leave sitting in an OS
      // notification centre when the user asked for contents to be hidden.
      redactedBody: review
        ? t("notifyReviewRedacted")
        : t("notifyFailedRedacted"),
    })
    void requestWindowAttention("work_task")
  }
}
