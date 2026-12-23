/**
 * Opened from the aux panel's task tab, the board starts on the project the
 * panel was showing — on its first paint, and only for that visit.
 */
import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { saveTasksTimeFilter } from "@/lib/tasks-board-filter-storage"
import type { WorkTask } from "@/lib/types"
import { peekTasksFocus, requestTasksFocus } from "@/lib/workbench-focus"

const view = {
  tasks: [] as WorkTask[],
  loading: false,
  refetch: vi.fn(async () => {}),
  refreshTasks: vi.fn(),
  addTask: vi.fn(),
  viewMode: "board" as "board" | "list",
}
vi.mock("@/contexts/tasks-view-context", () => ({
  useTasksView: () => view,
}))
vi.mock("@/stores/app-workspace-store", () => {
  const state = {
    folders: [
      { id: 1, name: "codeg", alias: null, parent_id: null, kind: "regular" },
      { id: 2, name: "site", alias: null, parent_id: null, kind: "regular" },
    ],
  }
  const useStore = Object.assign(
    (selector: (s: typeof state) => unknown) => selector(state),
    // Read at import by stores the page pulls in (the tab store).
    { getState: () => state, subscribe: () => () => {} }
  )
  return { useAppWorkspaceStore: useStore }
})
vi.mock("@/lib/api", () => ({
  workTaskGet: vi.fn().mockRejectedValue(new Error("not in this test")),
  workTaskArchive: vi.fn(),
  workTaskCreate: vi.fn(),
  workTaskDefer: vi.fn(),
  workTaskMergeUnqueue: vi.fn(),
  workTaskReorder: vi.fn(),
  workTaskStart: vi.fn(),
  workTaskUpdate: vi.fn(),
}))
// The detail sheet says which task it is open on, and which mount of the
// sheet shows it.
const sheet = vi.hoisted(() => ({ mounts: 0 }))
vi.mock("./task-detail-sheet", async () => {
  const { useState } = await import("react")
  return {
    TaskDetailSheet: function TaskDetailSheet({
      open,
      task,
    }: {
      open: boolean
      task: { title: string } | null
    }) {
      const [mount] = useState(() => ++sheet.mounts)
      return open ? (
        <div data-testid="task-detail" data-mount={String(mount)}>
          {task?.title}
        </div>
      ) : null
    },
  }
})
vi.mock("./task-editor-dialog", () => ({
  TaskEditorDialog: ({
    open,
    defaultFolderId,
  }: {
    open: boolean
    defaultFolderId: number | null
  }) =>
    open ? (
      <div data-testid="task-editor" data-folder={String(defaultFolderId)} />
    ) : null,
}))
vi.mock("./task-merge-dialog", () => ({ TaskMergeDialog: () => null }))
vi.mock("./task-complete-dialog", () => ({ TaskCompleteDialog: () => null }))
vi.mock("./task-deliver-pr-dialog", () => ({
  TaskDeliverPrDialog: () => null,
}))
vi.mock("./task-cancel-dialog", () => ({ TaskCancelDialog: () => null }))
vi.mock("./task-restart-dialog", () => ({ TaskRestartDialog: () => null }))
vi.mock("./task-schedule-dialog", () => ({ TaskScheduleDialog: () => null }))
vi.mock("./task-settings-dialog", () => ({
  TaskSettingsDialog: ({ open }: { open: boolean }) =>
    open ? <div data-testid="settings-dialog" /> : null,
}))
vi.mock("./task-transcript-dialog", () => ({
  TaskTranscriptDialog: () => null,
}))
// The pill reports which folder the board is scoped to.
vi.mock("@/components/shared/folder-select", () => ({
  FolderSelect: ({ value }: { value: number | null }) => (
    <div data-testid="folder-select" data-value={String(value)} />
  ),
}))

import {
  OPEN_NEW_TASK_EVENT,
  OPEN_TASK_SETTINGS_EVENT,
} from "./tasks-chrome-actions"
import { TasksPage } from "./tasks-page"

function task(overrides: Partial<WorkTask>): WorkTask {
  return {
    id: 1,
    folder_id: 1,
    title: "untitled",
    config: null,
    status: "todo",
    failure_reason: null,
    last_error: null,
    run_seq: 0,
    sort_order: 1,
    worktree_folder_id: null,
    conversation_id: null,
    connection_id: null,
    base_branch: null,
    base_sha: null,
    work_branch: null,
    cleanup_state: null,
    verdict: null,
    result_summary: null,
    files_changed: null,
    additions: null,
    deletions: null,
    merge_commit: null,
    preflight: null,
    archived_at: null,
    scheduled_at: null,
    created_at: "2026-10-14T00:00:00Z",
    updated_at: "2026-10-14T00:00:00Z",
    started_at: null,
    settled_at: null,
    finished_at: null,
    ...overrides,
  }
}

function page() {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TasksPage />
    </NextIntlClientProvider>
  )
}

function mount() {
  return render(page())
}

beforeEach(() => {
  localStorage.clear()
  saveTasksTimeFilter("all")
  view.tasks = [
    task({ id: 1, folder_id: 1, title: "Fix the login timeout" }),
    task({ id: 2, folder_id: 2, title: "Redesign the landing page" }),
  ]
})

describe("TasksPage opened from the aux panel", () => {
  it("starts on the panel's project, once", () => {
    requestTasksFocus({ folderId: 2 })
    const { unmount } = mount()
    expect(screen.getByTestId("folder-select")).toHaveAttribute(
      "data-value",
      "2"
    )
    expect(screen.getByText("Redesign the landing page")).toBeInTheDocument()
    expect(screen.queryByText("Fix the login timeout")).not.toBeInTheDocument()
    expect(peekTasksFocus()).toBeNull()

    // The next visit is an ordinary one: every project.
    unmount()
    mount()
    expect(screen.getByTestId("folder-select")).toHaveAttribute(
      "data-value",
      "null"
    )
    expect(screen.getByText("Fix the login timeout")).toBeInTheDocument()
  })

  it("opens the detail of the task it was asked for, once the board has it", () => {
    requestTasksFocus({ folderId: 2, taskId: 3 })
    const { rerender, unmount } = mount()
    // Not on the board yet (created a moment ago): nothing opens.
    expect(screen.queryByTestId("task-detail")).not.toBeInTheDocument()

    view.tasks = [
      ...view.tasks,
      task({ id: 3, folder_id: 2, title: "Write the release notes" }),
    ]
    rerender(page())
    expect(screen.getByTestId("task-detail")).toHaveTextContent(
      "Write the release notes"
    )
    expect(peekTasksFocus()).toBeNull()

    // The next visit opens no detail.
    unmount()
    mount()
    expect(screen.queryByTestId("task-detail")).not.toBeInTheDocument()
  })

  it("opens a task asked for while the board is already on screen", () => {
    requestTasksFocus({ folderId: 1 })
    mount()
    expect(screen.queryByTestId("task-detail")).not.toBeInTheDocument()

    // A notification about a task: no project, so the filter stays.
    act(() => requestTasksFocus({ folderId: null, taskId: 2 }))
    expect(screen.getByTestId("task-detail")).toHaveTextContent(
      "Redesign the landing page"
    )
    expect(screen.getByTestId("folder-select")).toHaveAttribute(
      "data-value",
      "1"
    )
    expect(peekTasksFocus()).toBeNull()
  })

  it("starts a fresh detail sheet when another task is asked for over an open one", () => {
    requestTasksFocus({ folderId: null, taskId: 1 })
    mount()
    const first = screen.getByTestId("task-detail")
    expect(first).toHaveTextContent("Fix the login timeout")
    const firstMount = first.getAttribute("data-mount")

    act(() => requestTasksFocus({ folderId: null, taskId: 2 }))
    const second = screen.getByTestId("task-detail")
    expect(second).toHaveTextContent("Redesign the landing page")
    expect(second.getAttribute("data-mount")).not.toBe(firstMount)
  })
})

describe("TasksPage settings", () => {
  it("opens its dialog when the corner button asks", () => {
    mount()
    act(() => {
      window.dispatchEvent(new Event(OPEN_TASK_SETTINGS_EVENT))
    })
    expect(screen.getByTestId("settings-dialog")).toBeInTheDocument()
  })

  it("hands them to the host instead, with the board's scope", () => {
    requestTasksFocus({ folderId: 2 })
    const onOpenSettings = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TasksPage onOpenSettings={onOpenSettings} />
      </NextIntlClientProvider>
    )
    act(() => {
      window.dispatchEvent(new Event(OPEN_TASK_SETTINGS_EVENT))
    })
    expect(onOpenSettings).toHaveBeenCalledWith(2)
    expect(screen.queryByTestId("settings-dialog")).toBeNull()
  })
})

describe("TasksPage new task", () => {
  it("keeps its own button, and ignores the header's ask", () => {
    mount()
    expect(screen.getByRole("button", { name: "New task" })).toBeInTheDocument()
    act(() => {
      window.dispatchEvent(new Event(OPEN_NEW_TASK_EVENT))
    })
    expect(screen.queryByTestId("task-editor")).toBeNull()
  })

  it("leaves it to the header when told, prefilled with the board's folder", () => {
    requestTasksFocus({ folderId: 2 })
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TasksPage newTaskInChrome />
      </NextIntlClientProvider>
    )
    expect(screen.queryByRole("button", { name: "New task" })).toBeNull()
    act(() => {
      window.dispatchEvent(new Event(OPEN_NEW_TASK_EVENT))
    })
    expect(screen.getByTestId("task-editor")).toHaveAttribute(
      "data-folder",
      "2"
    )
  })
})
