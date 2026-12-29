import { cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type { WorkTask } from "@/lib/types"
import { openUrl } from "@/lib/platform"
import { resetClock } from "@/lib/usage-limits/format"
import { TaskCard } from "./task-card"

// Partial mock: only the opener is stubbed, so anything else the card's module
// graph pulls from `@/lib/platform` later keeps its real implementation.
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  openUrl: vi.fn(async () => {}),
}))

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
    files_changed: 0,
    additions: 0,
    deletions: 0,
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

function renderCard(
  t: WorkTask,
  handlers?: Partial<Record<string, () => void>>,
  mergeQueueRank?: number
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
      <TaskCard
        task={t}
        folderName="repo"
        now={Date.parse("2026-08-01T01:00:00Z")}
        mergeQueueRank={mergeQueueRank}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

describe("TaskCard review primary", () => {
  it("offers completion — not a merge — when the task changed nothing", async () => {
    const onMerge = vi.fn()
    const onComplete = vi.fn()
    renderCard(task(), { onMerge, onComplete })

    expect(screen.queryByRole("button", { name: "Merge" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Complete" }))
    expect(onComplete).toHaveBeenCalledTimes(1)
    expect(onMerge).not.toHaveBeenCalled()
  })

  it("keeps the merge button once the task changed something", () => {
    const onMerge = vi.fn()
    const onComplete = vi.fn()
    renderCard(task({ files_changed: 3, additions: 20, deletions: 1 }), {
      onMerge,
      onComplete,
    })

    expect(screen.getByRole("button", { name: "Merge" })).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Complete" })).toBeNull()
  })

  it("offers the pull request right beside the merge", async () => {
    const onDeliverPr = vi.fn()
    renderCard(task({ files_changed: 3, additions: 20, deletions: 1 }), {
      onDeliverPr,
    })

    const merge = screen.getByRole("button", { name: "Merge" })
    const pr = screen.getByRole("button", { name: "Open pull request" })
    // Next to it, before the round secondaries.
    expect(merge.nextElementSibling).toBe(pr)
    await userEvent.click(pr)
    expect(onDeliverPr).toHaveBeenCalledTimes(1)
  })

  it("offers no pull request where there is nothing to merge", () => {
    renderCard(task({ files_changed: 0 }))
    expect(
      screen.queryByRole("button", { name: "Open pull request" })
    ).toBeNull()
  })

  it("says a queued task is waiting, and offers only the way out of the queue", async () => {
    // Already accepted: re-offering "Merge" would read as if the first click
    // never landed.
    const onUnqueueMerge = vi.fn()
    renderCard(
      task({
        files_changed: 3,
        merge_queued: {
          message: null,
          delete_worktree: true,
          queued_at: "2026-08-01T00:30:00Z",
        },
      }),
      { onUnqueueMerge }
    )

    expect(screen.getByText("Queued to merge")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Merge" })).toBeNull()
    await userEvent.click(
      screen.getByRole("button", { name: "Leave merge queue" })
    )
    expect(onUnqueueMerge).toHaveBeenCalledTimes(1)
  })

  it("spells out the place in line when others are ahead", () => {
    const queued = task({
      files_changed: 3,
      merge_queued: {
        message: null,
        delete_worktree: true,
        queued_at: "2026-08-01T00:30:00Z",
      },
    })
    // Next in line reads plainly — a number there would be noise.
    const first = renderCard(queued, undefined, 1)
    expect(screen.getByText("Queued to merge")).toBeInTheDocument()
    first.unmount()

    renderCard(queued, undefined, 2)
    expect(screen.getByText("Queued to merge · #2")).toBeInTheDocument()
  })
})

describe("TaskCard secondaries", () => {
  it("keeps the session viewer on an archived card", () => {
    // Archiving is exactly when someone wants to reread the session: the
    // "unarchive" primary must not displace the viewer.
    const onViewSession = vi.fn()
    renderCard(
      task({
        status: "done",
        archived_at: "2026-08-01T02:00:00Z",
        conversation_id: 42,
      }),
      { onViewSession }
    )
    expect(
      screen.getByRole("button", { name: "View session" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Unarchive" })
    ).toBeInTheDocument()
  })

  it("offers scheduling on a pending card, and only there", async () => {
    const onSchedule = vi.fn()
    renderCard(task({ status: "todo", files_changed: null }), { onSchedule })
    await userEvent.click(screen.getByRole("button", { name: "Schedule" }))
    expect(onSchedule).toHaveBeenCalledTimes(1)

    // A task that already has a run of its own has no start left to plan.
    renderCard(task({ status: "review" }))
    expect(screen.queryAllByRole("button", { name: "Schedule" })).toHaveLength(
      1
    )
  })

  it("shows the planned start on a pending card", () => {
    const planned = new Date(2026, 7, 8, 9, 30)
    renderCard(
      task({
        status: "todo",
        files_changed: null,
        scheduled_at: planned.toISOString(),
      })
    )
    expect(screen.getByTitle(/Scheduled to start at/)).toBeInTheDocument()
  })

  it("does not open the sheet when a footer button is activated by keyboard", async () => {
    const onOpen = vi.fn()
    const onMerge = vi.fn()
    renderCard(task({ files_changed: 3 }), { onOpen, onMerge })

    screen.getByRole("button", { name: "Merge" }).focus()
    await userEvent.keyboard("{Enter}")
    expect(onMerge).toHaveBeenCalledTimes(1)
    // The keydown bubbles to the card — which must neither open the sheet nor
    // cancel the button's own activation.
    expect(onOpen).not.toHaveBeenCalled()
  })
})

describe("TaskCard awaiting input", () => {
  const waiting = () => task({ status: "awaiting_input", conversation_id: 42 })

  it("leads with answering the agent, which opens its session", async () => {
    const onOpen = vi.fn()
    const onViewSession = vi.fn()
    const onCancel = vi.fn()
    renderCard(waiting(), { onOpen, onViewSession, onCancel })

    const respond = screen.getByRole("button", { name: "Respond" })
    // Filled: this is the card's one call to action.
    expect(respond).toHaveAttribute("data-variant", "default")
    // The hover text says what "respond" means for a first-time user.
    expect(respond).toHaveAttribute("title", enMessages.Tasks.actionRespondHint)
    await userEvent.click(respond)
    expect(onViewSession).toHaveBeenCalledTimes(1)
    expect(onCancel).not.toHaveBeenCalled()
    expect(onOpen).not.toHaveBeenCalled()
  })

  it("keeps cancel as a named secondary, and no second session button", async () => {
    const onCancel = vi.fn()
    renderCard(waiting(), { onCancel })

    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull()
    expect(screen.queryByRole("button", { name: "View session" })).toBeNull()
    const cancel = screen.getByRole("button", { name: "Cancel task" })
    expect(cancel).toHaveAttribute("data-variant", "outline")
    await userEvent.click(cancel)
    expect(onCancel).toHaveBeenCalledTimes(1)
  })
})

describe("TaskCard worktree-removed badge", () => {
  it("flags a deleted worktree in any status — done and canceled included", () => {
    // Detached after removal: the pointer is gone, the branch remains.
    renderCard(task({ status: "done", worktree_folder_id: null }))
    expect(screen.getByText("Worktree removed")).toBeInTheDocument()
  })

  it("flags a worktree whose directory vanished behind the app", () => {
    renderCard(task({ status: "canceled", worktree_missing: true }))
    expect(screen.getByText("Worktree removed")).toBeInTheDocument()
    // "Worktree kept" claims the opposite — it must stay silent here.
    expect(screen.queryByText("Worktree kept")).toBeNull()
  })

  it("keeps the kept-badge for a canceled task whose worktree is intact", () => {
    renderCard(task({ status: "canceled" }))
    expect(screen.getByText("Worktree kept")).toBeInTheDocument()
    expect(screen.queryByText("Worktree removed")).toBeNull()
  })

  it("says nothing on a just-created task that never initialized", () => {
    renderCard(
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
})

describe("TaskCard agent mark", () => {
  it("names the agent the task runs under", () => {
    renderCard(task({ agent_type: "claude_code" }))
    expect(screen.getByTitle("Claude Code")).toBeInTheDocument()
  })

  it("names the agent of a pick with an account, not the account", () => {
    renderCard(
      task({
        agent_type: null,
        config: {
          prompt_blocks: [],
          display_text: "",
          config_values: {},
          agent_type: "claude_code@work",
        },
      })
    )
    expect(screen.getByTitle("Claude Code")).toBeInTheDocument()
  })

  it("draws a placeholder when no agent is configured anywhere", () => {
    // The engine refuses to launch this state; the card still has to lay out
    // its title the way every other card does.
    renderCard(task({ agent_type: null }))
    expect(screen.queryByTitle("Claude Code")).toBeNull()
    expect(screen.getByText("Answer the question")).toBeInTheDocument()
  })
})

describe("TaskCard forge provenance", () => {
  const sourced = () =>
    task({
      source_kind: "forge_issue",
      source_meta: {
        provider: "github",
        server_host: "github.com",
        api_base: "https://api.github.com",
        account_id: "acct-1",
        owner_repo: "acme/widgets",
        number: 123,
        url: "https://github.com/acme/widgets/issues/123",
        title: "Answer the question",
      },
    })

  it("links to the work item it came from", () => {
    renderCard(sourced())
    expect(
      screen.getByRole("link", { name: "#123 · acme/widgets" })
    ).toHaveAttribute("href", "https://github.com/acme/widgets/issues/123")
  })

  it("opens the work item through the platform opener, not the card", async () => {
    // `target="_blank"` alone is inert in the desktop webview — the click has
    // to reach `openUrl`. And it must not also open the detail sheet.
    const onOpen = vi.fn()
    renderCard(sourced(), { onOpen })
    await userEvent.click(
      screen.getByRole("link", { name: "#123 · acme/widgets" })
    )
    expect(openUrl).toHaveBeenCalledWith(
      "https://github.com/acme/widgets/issues/123"
    )
    expect(onOpen).not.toHaveBeenCalled()
  })

  /** A task made from several issues links each of them — four, then a
   *  count — each straight to its own item. */
  it("links every issue of a task made from several", () => {
    const base = sourced()
    const items = [3, 5, 9, 12, 15, 21].map((number) => ({
      number,
      url: `https://github.com/acme/widgets/issues/${number}`,
      title: `issue ${number}`,
    }))
    renderCard({
      ...base,
      source_meta: { ...base.source_meta!, number: 3, items },
    })
    for (const number of [3, 5, 9, 12]) {
      expect(screen.getByRole("link", { name: `#${number}` })).toHaveAttribute(
        "href",
        `https://github.com/acme/widgets/issues/${number}`
      )
    }
    expect(screen.queryByRole("link", { name: "#15" })).toBeNull()
    expect(screen.getByText("+2")).toBeInTheDocument()
    expect(screen.getByText("· acme/widgets")).toBeInTheDocument()
  })

  it("keeps the link off the folder/branch line", () => {
    // A repo path beside `repo / task/7` either crowds it or truncates itself
    // into uselessness — the link owns its own row.
    renderCard(sourced())
    const link = screen.getByRole("link", { name: "#123 · acme/widgets" })
    const metaLine = screen.getByText("task/7").parentElement
    expect(metaLine).not.toBeNull()
    expect(metaLine?.contains(link)).toBe(false)
  })
})

describe("TaskCard extension source", () => {
  const fromJira = (url: string | null) =>
    task({
      ext_instance: "acme.jira",
      ext_source: { label: "Jira", key: "WEB-142", url },
    })

  it("names the item an extension's task is about, out to it", async () => {
    const onOpen = vi.fn()
    renderCard(fromJira("https://acme.atlassian.net/browse/WEB-142"), {
      onOpen,
    })
    const link = screen.getByRole("link", { name: "WEB-142 · Jira" })
    expect(link).toHaveAttribute(
      "href",
      "https://acme.atlassian.net/browse/WEB-142"
    )
    await userEvent.click(link)
    expect(openUrl).toHaveBeenCalledWith(
      "https://acme.atlassian.net/browse/WEB-142"
    )
    expect(onOpen).not.toHaveBeenCalled()
  })

  it("names it without a link when the extension gave no address", () => {
    renderCard(fromJira(null))
    expect(screen.getByText("WEB-142 · Jira")).toBeInTheDocument()
    expect(screen.queryByRole("link", { name: "WEB-142 · Jira" })).toBeNull()
  })

  it("draws no such row for any other task", () => {
    renderCard(task())
    expect(screen.queryByText(/WEB-142/)).toBeNull()
  })
})

describe("TaskCard live note", () => {
  it("explains a card that is parked on its context compaction", () => {
    // Card and row share `liveNote`, so this is the card's half of the same
    // contract: a resumed round spends `preparing` (retry, follow-up) or
    // `merging` (a landing) on a real agent turn, and until it ends the card
    // has nothing else to say for itself.
    renderCard(task({ status: "preparing", compacting: true }))
    expect(screen.getByText("Compacting the session context…")).toBeTruthy()
  })

  it("says the board is waiting on the background work the turn left going", () => {
    // The agent's own last word is usually "the tests are still running";
    // only the wait says the board is holding the task open for them.
    renderCard(
      task({
        status: "running",
        latest_progress: "full gate running",
        background_wait: {
          since: "2026-08-01T02:00:00Z",
          tasks: ["Run the test suite", "Wait for the gate"],
        },
      })
    )
    expect(
      screen.getByText("Waiting for 2 background tasks to finish…")
    ).toBeTruthy()
    expect(screen.queryByText("full gate running")).toBeNull()
  })

  it("still names a wait with nothing listed (a delegation, the agent's own turn)", () => {
    renderCard(
      task({
        status: "running",
        background_wait: { since: "2026-08-01T02:00:00Z", tasks: [] },
      })
    )
    expect(
      screen.getByText("Waiting for background work to finish…")
    ).toBeTruthy()
  })

  it("offers to stop waiting and settle now", async () => {
    const onStopBackgroundWait = vi.fn()
    renderCard(
      task({
        status: "running",
        background_wait: { since: "2026-08-01T02:00:00Z", tasks: ["dev"] },
      }),
      { onStopBackgroundWait }
    )
    await userEvent.click(screen.getByRole("button", { name: "Stop waiting" }))
    expect(onStopBackgroundWait).toHaveBeenCalledTimes(1)
  })

  it("says until when the turn waits for a usage limit", () => {
    const until = "2026-08-01T03:00:00Z"
    const waiting = {
      status: "running",
      latest_progress: "installing deps",
    } as const
    renderCard(task({ ...waiting, limit_wait: { until } }))
    // The queries collapse the clock's narrow no-break space.
    const clock = resetClock(
      Date.parse(until),
      Date.parse("2026-08-01T01:00:00Z"),
      "en"
    ).replace(/\s+/g, " ")
    expect(
      screen.getByText(`Waiting for the usage limit, continues ${clock}`)
    ).toBeTruthy()
    expect(screen.queryByText("installing deps")).toBeNull()
    cleanup()
    renderCard(task({ ...waiting, limit_wait: {} }))
    expect(
      screen.getByText("Waiting for the usage limit to reset")
    ).toBeTruthy()
  })

  it("says it for a start that waits, instead of a planned time", () => {
    const until = "2026-08-01T03:00:00Z"
    renderCard(
      task({ status: "todo", scheduled_at: until, limit_wait: { until } })
    )
    expect(
      screen.getByText(/^Waiting for the usage limit, continues/)
    ).toBeTruthy()
    expect(screen.queryByTitle(/^Scheduled to start/)).toBeNull()
  })

  it("shows this generation's milestone once the compaction is over", () => {
    renderCard(
      task({
        status: "running",
        compacting: false,
        latest_progress: "installing deps",
      })
    )
    expect(screen.getByText("installing deps")).toBeTruthy()
  })
})

describe("TaskCard handle later", () => {
  it("offers it beside a reviewed task's acceptance", async () => {
    const onDefer = vi.fn()
    const onMerge = vi.fn()
    renderCard(task({ files_changed: 3 }), { onDefer, onMerge })
    await userEvent.click(screen.getByRole("button", { name: "Handle later" }))
    expect(onDefer).toHaveBeenCalledTimes(1)
    expect(onMerge).not.toHaveBeenCalled()
  })

  it("says a deferred task is deferred and leads with the follow-up", async () => {
    const onFollowUp = vi.fn()
    const onDefer = vi.fn()
    const onOpen = vi.fn()
    renderCard(
      task({ files_changed: 3, deferred_at: "2026-08-01T02:00:00Z" }),
      { onFollowUp, onDefer, onOpen }
    )
    // The chip names the deferral; the review underneath rides its tooltip.
    expect(screen.getByTitle("Deferred · To review")).toHaveTextContent(
      "Deferred"
    )
    expect(screen.queryByRole("button", { name: "Merge" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Follow up" }))
    expect(onFollowUp).toHaveBeenCalledTimes(1)
    await userEvent.click(
      screen.getByRole("button", { name: "Back to Needs you" })
    )
    expect(onDefer).toHaveBeenCalledTimes(1)
    // Neither action opens the detail sheet underneath.
    expect(onOpen).not.toHaveBeenCalled()
  })

  it("keeps a deferred failure's retry, error and all", async () => {
    const onRetry = vi.fn()
    renderCard(
      task({
        status: "failed",
        last_error: "boom: exit 1",
        deferred_at: "2026-08-01T02:00:00Z",
      }),
      { onRetry }
    )
    expect(screen.getByTitle("Deferred · Failed")).toBeInTheDocument()
    expect(screen.getByText("boom: exit 1")).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Retry" }))
    expect(onRetry).toHaveBeenCalledTimes(1)
    expect(
      screen.getByRole("button", { name: "Back to Needs you" })
    ).toBeInTheDocument()
  })

  it("lets the primary label give way instead of the secondaries", () => {
    // A failed card carries four round secondaries; the primary is the one
    // control allowed to shrink, truncating its label (whole on hover).
    renderCard(task({ status: "failed", conversation_id: 3 }))
    const retry = screen.getByRole("button", { name: "Retry" })
    expect(retry).toHaveClass("min-w-0", "shrink")
    expect(retry).toHaveAttribute("title", "Retry")
    for (const name of ["Edit", "Handle later", "Archive", "View session"]) {
      expect(screen.getByRole("button", { name })).toBeInTheDocument()
    }
  })
})
