import { act, render, screen, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { WorkTask } from "@/lib/types"

const listMock = vi.fn()
const notifyMock = vi.fn()
const attentionMock = vi.fn()
let changedHandler: ((change?: unknown) => void) | null = null
let reconnectHandler: (() => void) | null = null

vi.mock("@/lib/api", () => ({
  workTaskList: (...args: unknown[]) => listMock(...args),
}))
vi.mock("@/lib/desktop-notification", () => ({
  notifyDesktop: (...args: unknown[]) => notifyMock(...args),
}))
vi.mock("@/lib/window-attention", () => ({
  requestWindowAttention: (...args: unknown[]) => attentionMock(...args),
}))
// Stable t — a fresh function per render loops the notification effect.
const stableT = (key: string, values?: Record<string, unknown>) =>
  values ? `${key}:${JSON.stringify(values)}` : key
vi.mock("next-intl", () => ({
  useTranslations: () => stableT,
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: {
    getState: () => ({ folders: [{ id: 1, name: "proj", alias: null }] }),
  },
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn((channel: string, cb: (change?: unknown) => void) => {
    if (channel === "task://changed") changedHandler = cb
    return Promise.resolve(() => {
      changedHandler = null
    })
  }),
  onTransportReconnect: vi.fn((cb: () => void) => {
    reconnectHandler = cb
    return () => {
      reconnectHandler = null
    }
  }),
}))

import { TasksViewProvider, useTasksView } from "./tasks-view-context"

function sample(id: number, status: WorkTask["status"]): WorkTask {
  return {
    id,
    folder_id: 1,
    title: `t${id}`,
    config: null,
    status,
    failure_reason: null,
    last_error: null,
    run_seq: 0,
    sort_order: id,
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
    created_at: "2026-08-01T00:00:00Z",
    updated_at: "2026-08-01T00:00:00Z",
    started_at: null,
    settled_at: null,
    finished_at: null,
  }
}

function Probe() {
  const { tasks, attentionCount } = useTasksView()
  return (
    <div>
      <span data-testid="count">{tasks.length}</span>
      <span data-testid="attention">{attentionCount}</span>
    </div>
  )
}

beforeEach(() => {
  listMock.mockReset()
  notifyMock.mockReset()
  attentionMock.mockReset()
  changedHandler = null
  reconnectHandler = null
})

describe("TasksViewProvider", () => {
  it("fetches on mount and refetches on task://changed nudges", async () => {
    listMock.mockResolvedValueOnce([sample(1, "todo")])
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe("1")
    )
    expect(listMock).toHaveBeenCalledTimes(1)

    // A backend nudge triggers a refetch that replaces the list.
    listMock.mockResolvedValueOnce([
      sample(1, "review"),
      sample(2, "awaiting_input"),
      sample(3, "running"),
    ])
    await act(async () => {
      changedHandler?.()
    })
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe("3")
    )
    // Attention = awaiting_input + review + failed (running excluded).
    expect(screen.getByTestId("attention").textContent).toBe("2")
  })

  it("leaves tasks put aside to handle later out of the badge", async () => {
    // The badge mirrors the "needs you" column: a reviewed or failed task the
    // user deferred waits under Done, and counting it would keep nagging about
    // exactly what they said can wait.
    listMock.mockResolvedValueOnce([
      sample(1, "review"),
      { ...sample(2, "review"), deferred_at: "2026-08-01T02:00:00Z" },
      { ...sample(3, "failed"), deferred_at: "2026-08-01T02:00:00Z" },
      sample(4, "failed"),
    ])
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe("4")
    )
    expect(screen.getByTestId("attention").textContent).toBe("2")
  })

  it("refetches on transport reconnect and keeps data on fetch errors", async () => {
    listMock.mockResolvedValueOnce([sample(1, "failed")])
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("attention").textContent).toBe("1")
    )

    // A transient error must not blank the board.
    listMock.mockRejectedValueOnce(new Error("boom"))
    await act(async () => {
      reconnectHandler?.()
    })
    await waitFor(() => expect(listMock).toHaveBeenCalledTimes(2))
    expect(screen.getByTestId("count").textContent).toBe("1")
  })

  it("notifies on review/failed flips but never for the initial load", async () => {
    listMock.mockResolvedValueOnce([sample(1, "review"), sample(2, "running")])
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe("2")
    )
    // Pre-existing review task = history, not news.
    expect(notifyMock).not.toHaveBeenCalled()
    expect(attentionMock).not.toHaveBeenCalled()

    listMock.mockResolvedValueOnce([sample(1, "review"), sample(2, "failed")])
    await act(async () => {
      changedHandler?.()
    })
    await waitFor(() => expect(notifyMock).toHaveBeenCalledTimes(1))
    expect(notifyMock).toHaveBeenCalledWith("work_task", {
      title: "proj - Codeg",
      body: expect.stringContaining("notifyFailed"),
      // Carries the task title, so it needs a variant that doesn't.
      redactedBody: "notifyFailedRedacted",
    })
    // The taskbar / Dock nudge rides along, under the same event.
    expect(attentionMock).toHaveBeenCalledTimes(1)
    expect(attentionMock).toHaveBeenCalledWith("work_task")
  })

  it("asks for attention when a task is ready for review, too", async () => {
    listMock.mockResolvedValueOnce([sample(1, "running")])
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe("1")
    )

    listMock.mockResolvedValueOnce([sample(1, "review")])
    await act(async () => {
      changedHandler?.()
    })
    await waitFor(() => expect(attentionMock).toHaveBeenCalledTimes(1))
    expect(attentionMock).toHaveBeenCalledWith("work_task")
    expect(notifyMock).toHaveBeenCalledWith(
      "work_task",
      expect.objectContaining({ body: expect.stringContaining("notifyReview") })
    )
  })

  /** A list answer to be given when the test says. */
  function held() {
    let resolve!: (list: WorkTask[]) => void
    const promise = new Promise<WorkTask[]>((r) => {
      resolve = r
    })
    return { promise, resolve }
  }
  const upsert = (id: number) => changedHandler?.({ kind: "upsert", id })

  async function renderListed(list: WorkTask[]) {
    listMock.mockResolvedValueOnce(list)
    render(
      <TasksViewProvider>
        <Probe />
      </TasksViewProvider>
    )
    await waitFor(() =>
      expect(screen.getByTestId("count").textContent).toBe(String(list.length))
    )
  }

  it("reads a named task alone, and drops one that is gone", async () => {
    await renderListed([sample(1, "todo"), sample(2, "todo")])

    listMock.mockResolvedValueOnce([sample(1, "failed")])
    await act(async () => upsert(1))
    expect(listMock).toHaveBeenLastCalledWith(null, [1])
    expect(screen.getByTestId("count").textContent).toBe("2")
    expect(screen.getByTestId("attention").textContent).toBe("1")

    listMock.mockResolvedValueOnce([])
    await act(async () => changedHandler?.({ kind: "deleted", id: 1 }))
    expect(screen.getByTestId("count").textContent).toBe("1")
    expect(listMock).toHaveBeenCalledTimes(3)
  })

  it("shows each step of a run of changes, though the next is asked for", async () => {
    await renderListed([sample(1, "todo")])
    const first = held()
    const second = held()
    listMock
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise)
    await act(async () => {
      upsert(1)
      upsert(1)
    })
    await act(async () => first.resolve([sample(1, "review")]))
    expect(screen.getByTestId("attention").textContent).toBe("1")
    // Shown, but not told of: the task is known to have changed since.
    expect(notifyMock).not.toHaveBeenCalled()
    await act(async () => second.resolve([sample(1, "canceled")]))
    expect(screen.getByTestId("attention").textContent).toBe("0")
    expect(notifyMock).not.toHaveBeenCalled()
  })

  it("asks for a burst of changed tasks together", async () => {
    await renderListed([1, 2, 3, 4, 5, 6].map((id) => sample(id, "todo")))
    const first = held()
    listMock.mockReturnValueOnce(first.promise)
    listMock.mockReturnValue(new Promise(() => {}))
    await act(async () => [1, 2, 3, 4, 5, 6].forEach(upsert))
    expect(listMock).toHaveBeenCalledTimes(4)
    await act(async () => first.resolve([sample(1, "failed")]))
    expect(listMock).toHaveBeenCalledTimes(5)
    expect(listMock).toHaveBeenLastCalledWith(null, [4, 5, 6])
    listMock.mockReset()
  })

  it("reads the whole list at the next change after a row's read failed", async () => {
    await renderListed([sample(1, "todo"), sample(2, "todo")])
    listMock.mockRejectedValueOnce(new Error("offline"))
    await act(async () => upsert(1))
    listMock.mockResolvedValueOnce([sample(2, "todo")])
    listMock.mockResolvedValueOnce([sample(1, "failed"), sample(2, "todo")])
    await act(async () => upsert(2))
    expect(listMock).toHaveBeenLastCalledWith(null)
    expect(screen.getByTestId("attention").textContent).toBe("1")
  })
})
