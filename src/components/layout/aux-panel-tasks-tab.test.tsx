/**
 * The aux panel's task tab: the active project's board as a column of
 * sections — what needs you first, Done folded — with the board's own cards,
 * editor and dialogs.
 */
import { act, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  resetTasksBoardFilterCacheForTests,
  resetTasksTimeFilterCacheForTests,
  saveTasksBoardFilter,
  saveTasksTimeFilter,
} from "@/lib/tasks-board-filter-storage"
import type { WorkTask } from "@/lib/types"
import { peekTasksFocus } from "@/lib/workbench-focus"

const scene = vi.hoisted(() => ({
  projectFolderId: 1 as number | null,
  setRoute: vi.fn(),
}))
const view = {
  tasks: [] as WorkTask[],
  loading: false,
  refetch: vi.fn(async () => {}),
  viewMode: "board" as "board" | "list",
}

vi.mock("@/contexts/tasks-view-context", () => ({
  useTasksView: () => view,
}))
vi.mock("@/hooks/use-active-project-folder", () => ({
  useActiveProjectFolderId: () => scene.projectFolderId,
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ setRoute: scene.setRoute }),
  // Read by `useAuxTabActive`; no route context means the conversation view.
  useOptionalWorkbenchRoute: () => null,
}))
vi.mock("@/stores/app-workspace-store", () => {
  const folders = [
    { id: 1, name: "codeg", alias: null, parent_id: null, kind: "regular" },
    { id: 2, name: "site", alias: null, parent_id: null, kind: "regular" },
  ]
  const state = { allFolders: folders, folders }
  const useStore = (selector: (s: typeof state) => unknown) => selector(state)
  return { useAppWorkspaceStore: useStore }
})
vi.mock("@/lib/api", () => ({
  // A reviewed local task's card reads its project's forge to word "create PR".
  folderForgeRemote: vi.fn().mockResolvedValue(null),
  workTaskArchive: vi.fn(),
  workTaskCreate: vi.fn(),
  workTaskDefer: vi.fn(),
  workTaskMergeUnqueue: vi.fn(),
  workTaskReorder: vi.fn(),
  workTaskStart: vi.fn(),
  workTaskUpdate: vi.fn(),
}))
// The editor reports what it was opened with; every other dialog stays shut.
vi.mock("@/components/tasks/task-editor-dialog", () => ({
  TaskEditorDialog: ({
    open,
    defaultFolderId,
  }: {
    open: boolean
    defaultFolderId: number | null
  }) =>
    open ? (
      <div role="dialog" data-default-folder={String(defaultFolderId)}>
        editor
      </div>
    ) : null,
}))
vi.mock("@/components/tasks/task-detail-sheet", () => ({
  TaskDetailSheet: ({
    open,
    task,
  }: {
    open: boolean
    task: WorkTask | null
  }) => (open && task ? <div role="dialog">{`detail #${task.id}`}</div> : null),
}))
vi.mock("@/components/tasks/task-merge-dialog", () => ({
  TaskMergeDialog: () => null,
}))
vi.mock("@/components/tasks/task-complete-dialog", () => ({
  TaskCompleteDialog: () => null,
}))
vi.mock("@/components/tasks/task-deliver-pr-dialog", () => ({
  TaskDeliverPrDialog: () => null,
}))
vi.mock("@/components/tasks/task-cancel-dialog", () => ({
  TaskCancelDialog: () => null,
}))
vi.mock("@/components/tasks/task-restart-dialog", () => ({
  TaskRestartDialog: () => null,
}))
vi.mock("@/components/tasks/task-follow-up-dialog", () => ({
  TaskFollowUpDialog: () => null,
}))
vi.mock("@/components/tasks/task-guide-dialog", () => ({
  TaskGuideDialog: () => null,
}))
vi.mock("@/components/tasks/task-schedule-dialog", () => ({
  TaskScheduleDialog: () => null,
}))
vi.mock("@/components/tasks/task-transcript-dialog", () => ({
  TaskTranscriptDialog: () => null,
}))
vi.mock("@/components/tasks/task-settings-dialog", () => ({
  TaskSettingsDialog: () => null,
}))
vi.mock("@/components/shared/folder-select", () => ({
  FolderSelect: () => null,
}))

import { TasksPage } from "@/components/tasks/tasks-page"
import { TasksAuxTab } from "./aux-panel-tasks-tab"
import { AuxTabHeadersProvider } from "./aux-panel-tab-header"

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
    updated_at: new Date(Date.now()).toISOString(),
    started_at: null,
    settled_at: null,
    finished_at: null,
    ...overrides,
  }
}

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TasksAuxTab />
    </NextIntlClientProvider>
  )
}

/** The tab as the desktop aux panel shows it: headed by an island header. */
function mountHeaded() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AuxTabHeadersProvider titleOf={() => "To-dos"}>
        <TasksAuxTab />
      </AuxTabHeadersProvider>
    </NextIntlClientProvider>
  )
}

function islandHeader(): HTMLElement {
  const header = document.querySelector<HTMLElement>("[data-island-header]")
  if (!header) throw new Error("no island header rendered")
  return header
}

/** The section headers, top to bottom, by their column name. */
function sections(): string[] {
  return screen
    .getAllByRole("button", { expanded: true })
    .concat(screen.queryAllByRole("button", { expanded: false }))
    .sort((a, b) =>
      a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1
    )
    .map((header) => header.textContent ?? "")
}

beforeEach(() => {
  localStorage.clear()
  resetTasksBoardFilterCacheForTests()
  resetTasksTimeFilterCacheForTests()
  scene.projectFolderId = 1
  scene.setRoute.mockClear()
  view.loading = false
  view.viewMode = "board"
  view.tasks = [
    task({ id: 1, title: "Fix the login timeout", status: "todo" }),
    task({ id: 2, title: "Write the release notes", status: "review" }),
    task({ id: 3, title: "Port the parser", status: "running" }),
    task({ id: 4, title: "Login page polish", status: "done" }),
    // Another project's: never on this tab.
    task({ id: 5, folder_id: 2, title: "Redesign the landing page" }),
  ]
})

describe("TasksAuxTab", () => {
  it("stacks the project's board, what needs you first and Done folded", () => {
    mount()
    expect(sections()).toEqual([
      "Needs you1",
      "In progress1",
      "To do1",
      "Done1",
    ])
    expect(screen.getByText("Write the release notes")).toBeInTheDocument()
    expect(screen.getByText("Port the parser")).toBeInTheDocument()
    expect(screen.getByText("Fix the login timeout")).toBeInTheDocument()
    // Folded until asked for.
    expect(screen.queryByText("Login page polish")).not.toBeInTheDocument()
    expect(
      screen.queryByText("Redesign the landing page")
    ).not.toBeInTheDocument()
  })

  it("unfolds a section from its header", async () => {
    const user = userEvent.setup()
    mount()
    const done = screen.getByRole("button", { name: /Done/, expanded: false })
    await user.click(done)
    expect(done).toHaveAttribute("aria-expanded", "true")
    expect(screen.getByText("Login page polish")).toBeInTheDocument()

    await user.click(screen.getByRole("button", { name: /Needs you/ }))
    expect(
      screen.queryByText("Write the release notes")
    ).not.toBeInTheDocument()
  })

  it("searches the project's tasks, opening every section with a hit", async () => {
    const user = userEvent.setup()
    mount()
    await user.type(
      screen.getByRole("textbox", { name: "Search tasks" }),
      "login"
    )
    // The folded Done section's hit is shown, not hidden behind the fold.
    expect(screen.getByText("Fix the login timeout")).toBeInTheDocument()
    expect(screen.getByText("Login page polish")).toBeInTheDocument()
    expect(screen.queryByText("Port the parser")).not.toBeInTheDocument()

    await user.type(
      screen.getByRole("textbox", { name: "Search tasks" }),
      " kubernetes"
    )
    const empty = screen.getByText("No tasks match “login kubernetes”")
      .parentElement as HTMLElement
    // The empty state's own way out, beside the field's ✕.
    await user.click(
      within(empty).getByRole("button", { name: "Clear search" })
    )
    expect(screen.getByText("Port the parser")).toBeInTheDocument()
  })

  it("opens a card's detail sheet", async () => {
    const user = userEvent.setup()
    mount()
    await user.click(screen.getByText("Port the parser"))
    expect(screen.getByRole("dialog")).toHaveTextContent("detail #3")
  })

  it("starts a new task in the active project", async () => {
    const user = userEvent.setup()
    mount()
    await user.click(screen.getByRole("button", { name: "New task" }))
    expect(screen.getByRole("dialog")).toHaveAttribute(
      "data-default-folder",
      "1"
    )
  })

  it("opens the board on this project", async () => {
    const user = userEvent.setup()
    mount()
    await user.click(screen.getByRole("button", { name: "Open full page" }))
    expect(peekTasksFocus()).toEqual({ folderId: 1 })
    expect(scene.setRoute).toHaveBeenCalledWith("tasks")
  })

  it("offers the first task on a project that has none", async () => {
    const user = userEvent.setup()
    scene.projectFolderId = 2
    view.tasks = view.tasks.filter((t) => t.folder_id !== 2)
    mount()
    const empty = screen.getByText(enMessages.Tasks.empty).parentElement
      ?.parentElement as HTMLElement
    await user.click(within(empty).getByRole("button", { name: "New task" }))
    expect(screen.getByRole("dialog")).toHaveAttribute(
      "data-default-folder",
      "2"
    )
  })

  it("follows the board's canceled / archived toggles as they change", async () => {
    const user = userEvent.setup()
    view.tasks = [
      ...view.tasks,
      task({ id: 7, title: "Drop the old importer", status: "canceled" }),
    ]
    mount()
    await user.click(screen.getByRole("button", { name: /Done/ }))
    // Canceled tasks show by default, as on the board.
    expect(screen.getByText("Drop the old importer")).toBeInTheDocument()

    // Switched off on the board, while this tab stays mounted.
    act(() =>
      saveTasksBoardFilter({ showCanceled: false, showArchived: false })
    )
    expect(screen.queryByText("Drop the old importer")).not.toBeInTheDocument()
    expect(screen.getByText("Login page polish")).toBeInTheDocument()
  })

  it("explains itself when there is no project", () => {
    scene.projectFolderId = null
    mount()
    expect(
      screen.getByText(enMessages.Folder.auxPanel.noFolderTitle)
    ).toBeInTheDocument()
  })

  it("keeps its actions in its own band outside the desktop panel", () => {
    mount()
    expect(document.querySelector("[data-island-header]")).toBeNull()
    expect(
      screen.getByRole("button", { name: "New task" }).parentElement
    ).toContainElement(screen.getByRole("textbox", { name: "Search tasks" }))
  })

  it("moves its count and actions up into the desktop island's header", async () => {
    const user = userEvent.setup()
    mountHeaded()
    const header = islandHeader()
    expect(within(header).getByRole("heading", { level: 2 })).toHaveTextContent(
      "To-dos"
    )
    // Every task the list holds, the folded Done section's included.
    expect(within(header).getByText("4")).toBeInTheDocument()
    // Placed once: up in the header, not also in the search band.
    expect(screen.getAllByRole("button", { name: "New task" })).toHaveLength(1)
    expect(
      within(header).queryByRole("textbox", { name: "Search tasks" })
    ).toBeNull()
    expect(
      screen.getByRole("textbox", { name: "Search tasks" })
    ).toBeInTheDocument()

    await user.click(
      within(header).getByRole("button", { name: "Open full page" })
    )
    expect(scene.setRoute).toHaveBeenCalledWith("tasks")
  })

  it("heads its empty state too", () => {
    scene.projectFolderId = null
    mountHeaded()
    expect(
      within(islandHeader()).getByRole("heading", { level: 2 })
    ).toHaveTextContent("To-dos")
    expect(
      screen.getByText(enMessages.Folder.auxPanel.noFolderTitle)
    ).toBeInTheDocument()
  })
})

describe("shared task time filter", () => {
  const now = Date.parse("2026-11-16T12:00:00Z")
  const day = 24 * 60 * 60 * 1000

  beforeEach(() => {
    vi.spyOn(Date, "now").mockReturnValue(now)
    view.tasks = [
      task({
        id: 1,
        title: "Recent fix",
        updated_at: new Date(now - day / 2).toISOString(),
      }),
      task({
        id: 2,
        title: "Weekly fix",
        updated_at: new Date(now - 3 * day).toISOString(),
      }),
      task({
        id: 3,
        title: "Monthly fix",
        updated_at: new Date(now - 20 * day).toISOString(),
      }),
      task({
        id: 4,
        title: "Older fix",
        updated_at: new Date(now - 45 * day).toISOString(),
      }),
    ]
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  function mountBoth() {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <section aria-label="Tasks page">
          <TasksPage />
        </section>
        <section aria-label="Project tasks">
          <TasksAuxTab />
        </section>
      </NextIntlClientProvider>
    )
  }

  const page = () => within(screen.getByRole("region", { name: "Tasks page" }))
  const sidebar = () =>
    within(screen.getByRole("region", { name: "Project tasks" }))

  it("defaults both views to all time and follows changes from either picker immediately", async () => {
    const user = userEvent.setup()
    mountBoth()
    for (const surface of [page(), sidebar()]) {
      expect(
        surface.getByRole("combobox", { name: "Updated: All time" })
      ).toBeInTheDocument()
      expect(surface.getByText("Older fix")).toBeInTheDocument()
    }

    await user.click(sidebar().getByRole("combobox", { name: /^Updated:/ }))
    await user.click(screen.getByRole("option", { name: "Last 24 hours" }))
    for (const surface of [page(), sidebar()]) {
      expect(
        surface.getByRole("combobox", { name: "Updated: Last 24 hours" })
      ).toBeInTheDocument()
      expect(surface.queryByText("Weekly fix")).not.toBeInTheDocument()
    }

    await user.click(page().getByRole("combobox", { name: /^Updated:/ }))
    await user.click(screen.getByRole("option", { name: "Last 30 days" }))
    for (const surface of [page(), sidebar()]) {
      expect(
        surface.getByRole("combobox", { name: "Updated: Last 30 days" })
      ).toBeInTheDocument()
      expect(surface.getByText("Monthly fix")).toBeInTheDocument()
      expect(surface.queryByText("Older fix")).not.toBeInTheDocument()
    }
  })

  it("remembers the chosen window for both views on the next visit", async () => {
    const user = userEvent.setup()
    const { unmount } = mountBoth()
    await user.click(sidebar().getByRole("combobox", { name: /^Updated:/ }))
    await user.click(screen.getByRole("option", { name: "Last 7 days" }))
    unmount()
    resetTasksTimeFilterCacheForTests()
    mountBoth()
    for (const surface of [page(), sidebar()]) {
      expect(
        surface.getByRole("combobox", { name: "Updated: Last 7 days" })
      ).toBeInTheDocument()
      expect(surface.getByText("Weekly fix")).toBeInTheDocument()
      expect(surface.queryByText("Monthly fix")).not.toBeInTheDocument()
    }
  })

  it("clears the shared time filter from the sidebar empty state", async () => {
    const user = userEvent.setup()
    view.tasks = [view.tasks[2]]
    saveTasksTimeFilter("7d")
    mountBoth()
    expect(sidebar().getByText(enMessages.Tasks.listEmpty)).toBeInTheDocument()
    await user.click(sidebar().getByRole("button", { name: "All time" }))
    for (const surface of [page(), sidebar()]) {
      expect(
        surface.getByRole("combobox", { name: "Updated: All time" })
      ).toBeInTheDocument()
      expect(surface.getByText("Monthly fix")).toBeInTheDocument()
    }
  })

  it("ages sidebar tasks out while it stays mounted", () => {
    vi.useFakeTimers()
    vi.setSystemTime(now)
    view.tasks = [
      task({
        title: "Expiring task",
        updated_at: new Date(now - 7 * day + 30_000).toISOString(),
      }),
    ]
    saveTasksTimeFilter("7d")
    mount()
    expect(screen.getByText("Expiring task")).toBeInTheDocument()
    act(() => {
      vi.advanceTimersByTime(60_000)
    })
    expect(screen.queryByText("Expiring task")).not.toBeInTheDocument()
    expect(screen.getByText(enMessages.Tasks.listEmpty)).toBeInTheDocument()
  })
})
