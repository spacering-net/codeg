import { act, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import { TooltipProvider } from "@/components/ui/tooltip"
import type { WorkTask } from "@/lib/types"
import { TaskRow, TaskRowStacked } from "./task-row"

function task(overrides?: Partial<WorkTask>): WorkTask {
  return {
    id: 7,
    folder_id: 1,
    title: "Answer the question",
    config: null,
    status: "review",
    failure_reason: null,
    last_error: null,
    run_seq: 1,
    sort_order: 1,
    worktree_folder_id: 9,
    conversation_id: null,
    connection_id: null,
    base_branch: "main",
    base_sha: "abc",
    work_branch: "task/7",
    cleanup_state: null,
    verdict: null,
    result_summary: null,
    files_changed: 3,
    additions: 10,
    deletions: 2,
    merge_commit: null,
    preflight: null,
    archived_at: null,
    scheduled_at: null,
    created_at: "2026-08-01T00:00:00Z",
    updated_at: "2026-08-01T00:00:00Z",
    started_at: null,
    settled_at: null,
    finished_at: null,
    ...overrides,
  }
}

function renderRow(
  t: WorkTask,
  handlers?: Partial<Record<string, () => void>>,
  Row: typeof TaskRow = TaskRow
) {
  const noop = () => {}
  const props = {
    onOpen: noop,
    onStart: noop,
    onCancel: noop,
    onRetry: noop,
    onRequeue: noop,
    onViewSession: noop,
    onMerge: noop,
    onDeliverPr: noop,
    onUnqueueMerge: noop,
    onComplete: noop,
    onArchive: noop,
    onDefer: noop,
    onFollowUp: noop,
    onEdit: noop,
    onSchedule: noop,
    onStopBackgroundWait: noop,
    onGuide: noop,
    ...handlers,
  }
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {/* TaskList mounts one per list; the rows' action tooltips need it. */}
      <TooltipProvider>
        <Row
          task={t}
          folderName="repo"
          now={Date.parse("2026-08-01T01:00:00Z")}
          {...props}
        />
      </TooltipProvider>
    </NextIntlClientProvider>
  )
}

describe("TaskRow", () => {
  it("says that the turn waits for a usage limit", () => {
    renderRow(task({ status: "running", limit_wait: {} }))
    expect(
      screen.getByText("Waiting for the usage limit to reset")
    ).toBeInTheDocument()
  })

  it("carries the same primary action the card derives for the status", async () => {
    const onMerge = vi.fn()
    renderRow(task(), { onMerge })
    await userEvent.click(screen.getByRole("button", { name: "Merge" }))
    expect(onMerge).toHaveBeenCalledTimes(1)
  })

  it("opens the detail sheet on the row, but not when an action is clicked", async () => {
    const onOpen = vi.fn()
    const onRetry = vi.fn()
    renderRow(task({ status: "failed" }), { onOpen, onRetry })

    await userEvent.click(screen.getByRole("button", { name: "Retry" }))
    expect(onRetry).toHaveBeenCalledTimes(1)
    // The action must not bubble into the row's own open handler.
    expect(onOpen).not.toHaveBeenCalled()

    await userEvent.click(screen.getByText("Answer the question"))
    expect(onOpen).toHaveBeenCalledTimes(1)
  })

  it("does not open the sheet when a row action is activated by keyboard", async () => {
    const onOpen = vi.fn()
    const onArchive = vi.fn()
    renderRow(task({ status: "done" }), { onOpen, onArchive })

    // Focusing opens the button's tooltip, so the raw DOM call needs its own
    // act() — user-event wraps its interactions but this isn't one.
    act(() => screen.getByRole("button", { name: "Archive" }).focus())
    await userEvent.keyboard("{Enter}")
    expect(onArchive).toHaveBeenCalledTimes(1)
    // The keydown bubbles to the row — which must neither open the sheet nor
    // cancel the button's own activation.
    expect(onOpen).not.toHaveBeenCalled()
  })

  it("keeps the session viewer on an archived task", async () => {
    const onViewSession = vi.fn()
    renderRow(
      task({
        status: "done",
        archived_at: "2026-08-01T02:00:00Z",
        conversation_id: 42,
      }),
      { onViewSession }
    )
    // Unarchive is the primary; the session viewer is a secondary — both are
    // on the row, named by their aria-label (the visible label is a tooltip).
    expect(
      screen.getByRole("button", { name: "Unarchive" })
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "View session" }))
    expect(onViewSession).toHaveBeenCalledTimes(1)
  })

  it("leads a task awaiting input with answering the agent", async () => {
    const onOpen = vi.fn()
    const onViewSession = vi.fn()
    const onCancel = vi.fn()
    renderRow(task({ status: "awaiting_input", conversation_id: 42 }), {
      onOpen,
      onViewSession,
      onCancel,
    })

    const respond = screen.getByRole("button", { name: "Respond" })
    // Filled: the row is waiting on the user.
    expect(respond).toHaveAttribute("data-variant", "default")
    // Icon-only, so the tooltip names the action AND says what it is for.
    await userEvent.hover(respond)
    const tip = await screen.findByRole("tooltip")
    expect(tip).toHaveTextContent("Respond")
    expect(tip).toHaveTextContent(enMessages.Tasks.actionRespondHint)
    await userEvent.click(respond)
    expect(onViewSession).toHaveBeenCalledTimes(1)
    expect(onOpen).not.toHaveBeenCalled()

    expect(screen.queryByRole("button", { name: "View session" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Cancel task" }))
    expect(onCancel).toHaveBeenCalledTimes(1)
  })

  it("does not open the detail sheet when a secondary action is clicked", async () => {
    const onOpen = vi.fn()
    const onEdit = vi.fn()
    const onSchedule = vi.fn()
    renderRow(task({ status: "todo" }), { onOpen, onEdit, onSchedule })

    // Every action is expanded on the row — no overflow menu to open first.
    await userEvent.click(screen.getByRole("button", { name: "Edit" }))
    expect(onEdit).toHaveBeenCalledTimes(1)
    await userEvent.click(screen.getByRole("button", { name: "Schedule" }))
    expect(onSchedule).toHaveBeenCalledTimes(1)
    expect(onOpen).not.toHaveBeenCalled()
  })

  it("shows the error of a failed task and the live progress of a running one", () => {
    const { unmount } = renderRow(
      task({ status: "failed", last_error: "boom: exit 1" })
    )
    expect(screen.getByText("boom: exit 1")).toBeTruthy()
    unmount()

    renderRow(task({ status: "running", latest_progress: "installing deps" }))
    expect(screen.getByText("installing deps")).toBeTruthy()
  })

  it("says a round is compacting, in every status that can be", () => {
    // The line exists for exactly this: a resumed round parks on its
    // pre-prompt compaction — `preparing` for a retry or a follow-up,
    // `merging` for a landing — and on a full context window that is minutes
    // with nothing else on screen to explain it.
    for (const status of ["preparing", "merging"] as const) {
      const { unmount } = renderRow(task({ status, compacting: true }))
      expect(screen.getByText("Compacting the session context…")).toBeTruthy()
      unmount()
    }

    // It outranks the agent's own last milestone: it is both the newer truth
    // and the one the user cannot otherwise account for.
    const { unmount } = renderRow(
      task({
        status: "merging",
        compacting: true,
        latest_progress: "installing deps",
      })
    )
    expect(screen.queryByText("installing deps")).toBeNull()
    unmount()

    // And a settled row never claims it, whatever a stale flag says.
    renderRow(task({ status: "review", compacting: true }))
    expect(screen.queryByText("Compacting the session context…")).toBeNull()
  })

  it("marks the row with the agent the task runs under", () => {
    const { unmount } = renderRow(task({ agent_type: "codex" }))
    expect(screen.getByTitle("Codex")).toBeInTheDocument()
    unmount()

    // A payload that never passed through the list's resolution still has the
    // task's own override to go on.
    renderRow(
      task({
        agent_type: null,
        config: {
          prompt_blocks: [],
          display_text: "",
          agent_type: "gemini",
          config_values: {},
        },
      })
    )
    expect(screen.getByTitle("Gemini CLI")).toBeInTheDocument()
  })

  it("badges a deleted worktree, but not a task that never had one", () => {
    const { unmount } = renderRow(
      task({ status: "done", worktree_folder_id: null })
    )
    expect(screen.getByText("Worktree removed")).toBeInTheDocument()
    unmount()

    renderRow(
      task({
        status: "todo",
        files_changed: null,
        worktree_folder_id: null,
        work_branch: null,
        base_branch: null,
        base_sha: null,
      })
    )
    expect(screen.queryByText("Worktree removed")).toBeNull()
  })

  it("puts a reviewed row aside, and a deferred row stops asking for the user", async () => {
    const onDefer = vi.fn()
    const { unmount } = renderRow(task(), { onDefer })
    // Waiting on the user: the primary is filled.
    expect(screen.getByRole("button", { name: "Merge" })).toHaveAttribute(
      "data-variant",
      "default"
    )
    await userEvent.click(screen.getByRole("button", { name: "Handle later" }))
    expect(onDefer).toHaveBeenCalledTimes(1)
    unmount()

    const onFollowUp = vi.fn()
    const onBack = vi.fn()
    renderRow(task({ deferred_at: "2026-08-01T02:00:00Z" }), {
      onFollowUp,
      onDefer: onBack,
    })
    expect(screen.getByText("Deferred")).toBeInTheDocument()
    // Put aside by the user's own word: the follow-up leads, but outlined —
    // the filled button is reserved for rows that are waiting right now.
    const followUp = screen.getByRole("button", { name: "Follow up" })
    expect(followUp).toHaveAttribute("data-variant", "outline")
    await userEvent.click(followUp)
    expect(onFollowUp).toHaveBeenCalledTimes(1)
    await userEvent.click(
      screen.getByRole("button", { name: "Back to Needs you" })
    )
    expect(onBack).toHaveBeenCalledTimes(1)
    expect(screen.queryByRole("button", { name: "Merge" })).toBeNull()
  })
})

describe("TaskRowStacked", () => {
  it("puts the status, where it lives and its diff under the title", () => {
    renderRow(task({ result_summary: "Answered it" }), {}, TaskRowStacked)
    expect(screen.getByText("Answer the question")).toBeInTheDocument()
    expect(screen.getByText(enMessages.Tasks.statusReview)).toBeInTheDocument()
    expect(screen.getByText("Answered it")).toBeInTheDocument()
    expect(screen.getByText("repo")).toBeInTheDocument()
    expect(screen.getByText("task/7")).toBeInTheDocument()
    expect(screen.getByText("+10")).toBeInTheDocument()
    expect(screen.getByText("-2")).toBeInTheDocument()
    // No action on the row itself: they are behind "more".
    expect(screen.queryByRole("button", { name: "Merge" })).toBeNull()
  })

  it("shows no status its section is named after, but reads it out", () => {
    const { statusTodo, statusQueued, statusDone, statusDeferred } =
      enMessages.Tasks
    const { unmount } = renderRow(task({ status: "todo" }), {}, TaskRowStacked)
    expect(screen.getByText(statusTodo)).toHaveClass("sr-only")
    expect(screen.getByText("repo")).toBeInTheDocument()
    unmount()
    const queued = renderRow(task({ status: "queued" }), {}, TaskRowStacked)
    expect(screen.getByText(statusQueued)).not.toHaveClass("sr-only")
    queued.unmount()
    // Put aside, it stands under Done without being it.
    renderRow(
      task({ status: "review", deferred_at: "2026-12-20T00:00:00Z" }),
      {},
      TaskRowStacked
    )
    expect(screen.getByText(statusDeferred)).toBeInTheDocument()
    expect(screen.queryByText(statusDone)).toBeNull()
  })

  it("lists every action under more, and neither opens the sheet", async () => {
    const user = userEvent.setup()
    const onOpen = vi.fn()
    const onRetry = vi.fn()
    const onArchive = vi.fn()
    renderRow(
      task({ status: "failed", last_error: "boom: exit 1" }),
      { onOpen, onRetry, onArchive },
      TaskRowStacked
    )
    expect(screen.getByText("boom: exit 1")).toBeInTheDocument()

    const more = screen.getByRole("button", {
      name: enMessages.Tasks.moreActions,
    })
    await user.click(more)
    expect(screen.getByRole("menuitem", { name: "Archive" })).toBeTruthy()
    await user.click(screen.getByRole("menuitem", { name: "Retry" }))
    expect(onRetry).toHaveBeenCalledTimes(1)

    await user.click(more)
    await user.click(screen.getByRole("menuitem", { name: "Archive" }))
    expect(onArchive).toHaveBeenCalledTimes(1)
    expect(onOpen).not.toHaveBeenCalled()

    await user.click(screen.getByText("Answer the question"))
    expect(onOpen).toHaveBeenCalledTimes(1)
  })

  it("names an action whose label alone leaves one guessing", async () => {
    const user = userEvent.setup()
    renderRow(
      task({ status: "awaiting_input", conversation_id: 42 }),
      {},
      TaskRowStacked
    )
    await user.click(
      screen.getByRole("button", { name: enMessages.Tasks.moreActions })
    )
    expect(screen.getByRole("menuitem", { name: /Respond/ })).toHaveTextContent(
      enMessages.Tasks.actionRespondHint
    )
  })
})
