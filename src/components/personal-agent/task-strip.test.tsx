import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import zhMessages from "@/i18n/messages/zh-CN.json"
import type { DispatchInfo, TaskFacts, TimelineRow } from "@/lib/types"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"
import { usePersonalAgentActivity } from "@/stores/personal-agent-activity-store"

const api = vi.hoisted(() => ({
  // What a card's local Markdown images are read with.
  readWorkspaceFileBase64: vi.fn(),
  readFileBase64: vi.fn(),
  personalAgentActivityDismiss: vi.fn(async () => {}),
  personalAgentNoticeIgnore: vi.fn(async () => {}),
  personalAgentDispatchStop: vi.fn(
    async (): Promise<{
      outcome: string
      by?: string
      updated_at?: string
    }> => ({
      outcome: "stopped",
    })
  ),
}))
const opener = vi.hoisted(() => ({
  openInSystemBrowser: vi.fn(async () => {}),
}))
const pa = vi.hoisted(() => ({ dispatchById: new Map<number, unknown>() }))
const toasts = vi.hoisted(() => ({ message: vi.fn(), error: vi.fn() }))
vi.mock("@/lib/api", () => api)
vi.mock("@/lib/link-open", () => opener)
vi.mock("sonner", () => ({ toast: toasts }))
vi.mock("@/stores/personal-agent-roster-store", async (original) => ({
  ...(await original<object>()),
  useRoster: () => null,
}))
vi.mock("@/contexts/personal-agent-context", () => ({
  useBotId: () => 4,
  usePersonalAgent: () => ({
    botId: 4,
    dispatchById: pa.dispatchById,
    quoted: new Map(),
    requestQuoted: () => {},
    rows: [],
  }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ setRoute: vi.fn(), openConversations: vi.fn() }),
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: vi.fn() }),
}))

import { EventCard, WorkCard } from "./event-card"
import { buildMessageItems, type MessageItem } from "./message-items"
import { PageScopeContext, type PageScope } from "./shared"
import {
  LadderChip,
  TaskActions,
  TaskStrip,
  WorkStopButton,
  workStoppable,
} from "./task-strip"

function facts(patch: Partial<TaskFacts> = {}): TaskFacts {
  return {
    task_id: 7,
    status: "running",
    run_seq: 1,
    updated_at: "2026-11-10T09:00:00Z",
    folder_id: 2,
    branch: "pa/fix-cold-start",
    base_branch: "main",
    files_changed: 6,
    additions: 214,
    deletions: 37,
    pr_url: null,
    pr_number: null,
    completion_kind: null,
    conversation_id: 30,
    connection_id: "c7",
    started_at: "2026-11-10T09:00:00Z",
    finished_at: null,
    pr: null,
    ...patch,
  }
}

function dispatch(patch: Partial<DispatchInfo> = {}): DispatchInfo {
  return {
    id: 234,
    mode: "task",
    work: {
      name: "Nova",
      bot_uid: "u4",
      agent_type: "codex",
      agent_options: { config_values: {} },
      label_snapshot: null,
      instructions: "",
    },
    folder_id: 2,
    folder_name: "my-app",
    deliverable: null,
    title: "Fix the cold start",
    prompt: "Fix it",
    work_task_id: 7,
    conversation_id: null,
    conversation_folder_id: null,
    connection_id: null,
    state: "running",
    result_excerpt: null,
    error: null,
    on_done: null,
    turns: 1,
    created_at: "2026-11-10T09:00:00Z",
    updated_at: "2026-11-10T10:00:00Z",
    finished_at: null,
    ladder: "working",
    task: facts(),
    task_damaged: false,
    ...patch,
  } as DispatchInfo
}

function scope(patch: Partial<PageScope> = {}): PageScope {
  return {
    readOnly: false,
    agentName: "Nova",
    liveRowId: null,
    connectionId: null,
    agentType: null,
    onQuote: vi.fn(),
    jumpTo: vi.fn(),
    rowsById: new Map(),
    ...patch,
  }
}

function draw(
  node: React.ReactNode,
  { readOnly = false, zh = false }: { readOnly?: boolean; zh?: boolean } = {}
) {
  return render(
    <NextIntlClientProvider
      locale={zh ? "zh-CN" : "en"}
      messages={zh ? zhMessages : enMessages}
    >
      <PageScopeContext.Provider value={scope({ readOnly })}>
        {node}
      </PageScopeContext.Provider>
    </NextIntlClientProvider>
  )
}

function result(id: number, data: Record<string, unknown>): TimelineRow {
  return {
    id,
    segment_id: 1,
    batch_id: null,
    kind: "result",
    status: null,
    body: "Fix the cold start",
    data: {
      agent_type: "codex",
      title: "Fix the cold start",
      mode: "task",
      work_task_id: 7,
      ...data,
    },
    dispatch_id: 234,
    ref_id: null,
    reply_to: null,
    read_at: null,
    event_id: null,
    seen_at: "2026-11-10T10:00:00Z",
    created_at: "2026-11-10T10:00:00Z",
    updated_at: "2026-11-10T10:00:00Z",
  }
}

beforeEach(() => {
  pa.dispatchById = new Map()
  usePersonalAgentUi.setState({ work: null, workOpen: false })
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

describe("the task card", () => {
  it("says where the task stands, on what branch and project, and what it changed", () => {
    const { container } = draw(<TaskStrip d={dispatch()} chip />)
    expect(
      container
        .querySelector("[data-pa-ladder]")
        ?.getAttribute("data-pa-ladder")
    ).toBe("working")
    expect(container.querySelector("[data-pa-ladder]")?.textContent).toBe(
      "Working"
    )
    expect(container.querySelector("[data-pa-task-branch]")?.textContent).toBe(
      "pa/fix-cold-start"
    )
    expect(container.textContent).toContain("my-app")
    expect(container.querySelector("[data-pa-task-diff]")?.textContent).toBe(
      "+214 −37, 6 files"
    )
    // No pull request yet: nothing to view, nothing to say of one.
    expect(screen.queryByRole("button", { name: "View PR" })).toBeNull()
    expect(container.querySelector("[data-pa-task-pr]")).toBeNull()
  })

  it("says the diff and a pull request in the owner's language", () => {
    const { container } = draw(
      <TaskStrip
        d={dispatch({
          ladder: "pr_open",
          state: "completed",
          task: facts({
            status: "done",
            completion_kind: "delivered_pr",
            pr_url: "https://github.com/o/r/pull/9",
            pr_number: 9,
            files_changed: 1,
          }),
        })}
      />,
      { zh: true }
    )
    expect(container.querySelector("[data-pa-task-diff]")?.textContent).toBe(
      "+214 −37，1 个文件"
    )
    expect(container.querySelector("[data-pa-task-pr]")?.textContent).toBe(
      "已提 PR · codeg 没在看护它"
    )
    // Left out of the strip: the row above says the rung.
    expect(container.querySelector("[data-pa-ladder]")).toBeNull()
  })

  it("views the pull request, opens the session and stops the work", async () => {
    // In review, being checked: still under way.
    const d = dispatch({
      ladder: "checking",
      state: "review",
      task: facts({
        status: "review",
        pr_url: "https://github.com/o/r/pull/9",
      }),
    })
    draw(
      <>
        <TaskActions d={d} />
        <WorkStopButton d={d} />
      </>
    )
    fireEvent.click(screen.getByRole("button", { name: "View PR" }))
    expect(opener.openInSystemBrowser).toHaveBeenCalledWith(
      "https://github.com/o/r/pull/9"
    )
    fireEvent.click(
      screen.getByRole("button", { name: "View the work session" })
    )
    expect(usePersonalAgentUi.getState().work).toMatchObject({
      dispatchId: 234,
      workTaskId: 7,
    })
    const stop = screen.getByRole("button", { name: "Stop" })
    api.personalAgentDispatchStop.mockResolvedValueOnce({
      outcome: "past_stopping",
    })
    fireEvent.click(stop)
    // With what the card read: a stale one stops nothing new.
    expect(api.personalAgentDispatchStop).toHaveBeenCalledWith(4, 234, {
      updatedAt: d.updated_at,
      runSeq: 1,
      taskUpdatedAt: "2026-11-10T09:00:00Z",
    })
    expect(stop.hasAttribute("disabled")).toBe(true)
    // Past stopping by the time it arrived: said so.
    await waitFor(() =>
      expect(toasts.message).toHaveBeenCalledWith(
        "Too late to stop: it has finished or is merging"
      )
    )
  })

  it("stops a chat or a session too, and says when the board will not", async () => {
    // A session's work: no board task.
    const d = dispatch({ mode: "session", state: "waiting_input", task: null })
    const { rerender } = draw(<WorkStopButton d={d} />)
    const stop = screen.getByRole("button", { name: "Stop" })
    api.personalAgentDispatchStop.mockResolvedValueOnce({
      outcome: "stopped",
      by: "owner",
      updated_at: "2026-11-10T10:00:00Z",
    })
    fireEvent.click(stop)
    // Off until the work is read again past the stop.
    await waitFor(() => expect(stop.hasAttribute("disabled")).toBe(true))
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PageScopeContext.Provider value={scope()}>
          <WorkStopButton
            d={{ ...d, state: "running", updated_at: "2026-11-10T10:00:01Z" }}
          />
        </PageScopeContext.Provider>
      </NextIntlClientProvider>
    )
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Stop" }).hasAttribute("disabled")
      ).toBe(false)
    )
    api.personalAgentDispatchStop.mockResolvedValueOnce({
      outcome: "board_refused",
    })
    fireEvent.click(screen.getByRole("button", { name: "Stop" }))
    await waitFor(() =>
      expect(toasts.message).toHaveBeenCalledWith(
        "The board won't cancel its task now (it is merging or done)"
      )
    )
  })

  it("offers no stop on work done and ready to merge: stopping would throw it away", () => {
    draw(
      <WorkStopButton
        d={dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review" }),
        })}
      />
    )
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  it("offers no stop on settled work, nor on a read-only page", () => {
    const merged = draw(
      <TaskActions
        d={dispatch({
          ladder: "merged",
          state: "completed",
          task: facts({ status: "done", completion_kind: "merged" }),
        })}
      />
    )
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    merged.unmount()
    draw(<TaskActions d={dispatch()} />, { readOnly: true })
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    expect(
      screen.getByRole("button", { name: "View the work session" })
    ).toBeTruthy()
  })

  it("leaves out a diff it does not know", () => {
    const { container } = draw(
      <TaskStrip
        d={dispatch({ task: facts({ additions: null, deletions: null }) })}
      />
    )
    expect(container.querySelector("[data-pa-task-diff]")).toBeNull()
  })

  it("says a task record it could not read is unknown, and stops nothing on it", () => {
    const damaged = dispatch({
      ladder: "unknown",
      task: null,
      task_damaged: true,
    })
    const { container } = draw(<LadderChip ladder="unknown" />)
    const chip = container.querySelector("[data-pa-ladder]")
    expect(chip?.getAttribute("data-pa-ladder")).toBe("unknown")
    expect(chip?.textContent).toBe("Status unknown")
    expect(chip?.getAttribute("title")).toContain("damaged")
    // A stop cannot reach a state nobody read — even one that says running.
    expect(workStoppable(damaged, false)).toBe(false)
    expect(workStoppable(dispatch({ state: "running" }), false)).toBe(true)
  })

  it("draws each rung on its tone", () => {
    const { container } = draw(
      <>
        <LadderChip ladder="mergeable" />
        <LadderChip ladder="failed" />
        <LadderChip ladder={null} />
      </>
    )
    const chips = container.querySelectorAll("[data-pa-ladder]")
    expect(chips).toHaveLength(2)
    expect(chips[0].className).toContain("text-teal-700")
    expect(chips[1].className).toContain("text-red-700")
  })
})

describe("the task card on the news", () => {
  function events(rows: TimelineRow[]) {
    return buildMessageItems(rows).filter(
      (i): i is Extract<MessageItem, { kind: "event" }> => i.kind === "event"
    )
  }

  it("rides the latest news of its work only, which says how it stood then", () => {
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "mergeable", state: "review" })],
    ])
    const [older, latest] = events([
      result(1, { state: "waiting_input", ladder: "waiting_you" }),
      result(2, { state: "review", ladder: "mergeable" }),
    ])
    const first = draw(<EventCard item={older} />)
    // How it stood then, on the row; no card.
    expect(
      first.container.querySelector("[data-pa-work] [data-pa-ladder]")
        ?.textContent
    ).toBe("Waiting for you")
    expect(first.container.querySelector("[data-pa-task-strip]")).toBeNull()
    first.unmount()
    const second = draw(<EventCard item={latest} />)
    const strip = second.container.querySelector("[data-pa-task-strip]")!
    expect(strip).toBeTruthy()
    // The row says the rung it stands on: the strip does not repeat it.
    expect(strip.querySelector("[data-pa-ladder]")).toBeNull()
    expect(strip.textContent).toContain("+214 −37, 6 files")
    // The card in its parts: the work its head, where it stands a band of
    // its own, its buttons the last band — not in the strip.
    const sheet = second.container.querySelector("[data-pa-event-card]")!
    const parts = [...sheet.children]
    expect(parts[0].getAttribute("data-pa-work")).toBe("head")
    expect(strip.closest("[data-pa-sheet-part]")).toBe(parts[1])
    expect(parts[parts.length - 1]?.hasAttribute("data-pa-sheet-actions")).toBe(
      true
    )
    expect(strip.querySelector("button")).toBeNull()
    expect(
      parts[parts.length - 1]?.querySelector('[data-pa-task-act="open"]')
    ).toBeTruthy()
  })

  it("says on its head that the board is merging it, and nothing to stop", () => {
    // Read after the news came.
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "merging",
          state: "running",
          updated_at: "2026-11-10T10:05:00Z",
        }),
      ],
    ])
    const [news] = events([result(1, { state: "review", ladder: "mergeable" })])
    const { container } = draw(<EventCard item={news} />)
    const chips = container.querySelectorAll("[data-pa-ladder]")
    expect(chips).toHaveLength(1)
    expect(chips[0].closest("[data-pa-work]")).toBeTruthy()
    expect(chips[0].textContent).toBe("Merging")
    // The board is landing it: past stopping.
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  it("keeps what the news says until the page read the work past it", () => {
    // Read before the news came, the work still running then.
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "working", state: "running" })],
    ])
    const [news] = events([result(1, { state: "failed", ladder: "failed" })])
    const { container } = draw(<EventCard item={news} />)
    expect(
      container.querySelector("[data-pa-work] [data-pa-ladder]")?.textContent
    ).toBe("Failed")
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  it("leaves where work under way again stands to its own card", () => {
    // A follow-up runs, its card under the news: that card says so and can
    // stop it; the news says how the work stood when it came, no task card,
    // no [Stop].
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "working", state: "running" })],
    ])
    const followup: TimelineRow = {
      ...result(2, { followup: true }),
      kind: "dispatch",
      batch_id: 5,
    }
    const items = buildMessageItems(
      [result(1, { state: "review", ladder: "mergeable" }), followup],
      new Set([234])
    )
    expect(items.some((i) => i.kind === "work")).toBe(true)
    const news = items.find(
      (i): i is Extract<MessageItem, { kind: "event" }> => i.kind === "event"
    )!
    expect(news.behind).toBe(true)
    const { container } = draw(<EventCard item={news} />)
    expect(
      container.querySelector("[data-pa-work] [data-pa-ladder]")?.textContent
    ).toBe("Ready to merge")
    expect(container.querySelector("[data-pa-task-strip]")).toBeNull()
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  it("says where the work stands now on its latest news once it moved on", () => {
    // The news came while the work was being checked; the check passed and
    // it was accepted since: the head says so, and says it once.
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review" }),
        }),
      ],
    ])
    const [news] = events([result(1, { state: "review", ladder: "checking" })])
    const { container } = draw(<EventCard item={news} />)
    const chips = container.querySelectorAll("[data-pa-ladder]")
    expect(chips).toHaveLength(1)
    expect(chips[0].closest("[data-pa-work]")).toBeTruthy()
    expect(chips[0].textContent).toBe("Ready to merge")
    // Done and waiting to be merged: nothing to stop.
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
  })

  it("keeps the state chip on news from before the ladder", () => {
    const [news] = events([result(1, { state: "completed" })])
    const { container } = draw(<EventCard item={news} />)
    expect(container.querySelector("[data-pa-ladder]")).toBeNull()
    expect(container.querySelector("[data-pa-work]")?.textContent).toContain(
      "Done"
    )
  })
})

describe("work under way, as its card", () => {
  it("is the card its news will be: the head, what it was handed, [Stop]", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "working",
          state: "running",
          handoff: {
            version: 1,
            delivered_version: 1,
            owner_excerpt: "Make the cold start fast",
            task_excerpt: null,
            notes: "Profile first.",
            sources: ["#1"],
            pending: false,
          },
        }),
      ],
    ])
    const handed: TimelineRow = {
      ...result(1, {}),
      kind: "dispatch",
      batch_id: 3,
    }
    const [item] = buildMessageItems([handed], new Set([234])).filter(
      (i): i is Extract<MessageItem, { kind: "work" }> => i.kind === "work"
    )
    const { container } = draw(<WorkCard item={item} />)
    const sheet = container.querySelector("[data-pa-work-card]")!
    expect(sheet.querySelector("[data-pa-work='head']")?.textContent).toContain(
      "Fix the cold start"
    )
    expect(sheet.querySelector("[data-pa-ladder]")?.textContent).toBe("Working")
    expect(sheet.querySelector("[data-pa-owner-words]")?.textContent).toBe(
      "Make the cold start fast"
    )
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy()
  })

  it("offers the board's next step as the work stands: [Merge…] once accepted, [Review] in review, none while checked", () => {
    const handed: TimelineRow = {
      ...result(1, {}),
      kind: "dispatch",
      batch_id: 3,
    }
    const card = () =>
      buildMessageItems([handed]).find(
        (i): i is Extract<MessageItem, { kind: "work" }> => i.kind === "work"
      )!
    const go = () =>
      document.querySelector<HTMLElement>("[data-pa-acceptance-go]")
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review", next: "merge_ready" }),
        }),
      ],
    ])
    draw(<WorkCard item={card()} />)
    expect(go()?.textContent).toBe("Merge…")
    fireEvent.click(go()!)
    expect(usePersonalAgentUi.getState().work?.dispatchId).toBe(234)
    cleanup()
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "waiting_you",
          state: "review",
          task: facts({ status: "review", next: "review" }),
        }),
      ],
    ])
    draw(<WorkCard item={card()} />)
    expect(go()?.textContent).toBe("Review")
    cleanup()
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "checking",
          state: "review",
          task: facts({ status: "review", next: "review" }),
        }),
      ],
    ])
    draw(<WorkCard item={card()} />)
    expect(go()).toBeNull()
  })
})

describe("cards drawn as lines", () => {
  const handed: TimelineRow = {
    ...result(1, {}),
    kind: "dispatch",
    batch_id: 3,
    data: { mode: "task", title: "Fix the cold start" },
  }
  const guided: TimelineRow = {
    ...result(2, {}),
    kind: "dispatch",
    batch_id: 4,
    data: {
      mode: "task",
      followup: true,
      guide: "steered",
      excerpt: '<codeg-handoff dispatch="d234" version="2">\nThis adds to…',
      handoff: {
        version: 2,
        owner_excerpt: "Make it natural and calm",
        task_excerpt: null,
        notes: "Natural colours, room to breathe.",
        sources: ["#480", "note:1"],
      },
    },
  }

  it("draws a follow-up as a line, its card a click away", () => {
    pa.dispatchById = new Map([[234, dispatch()]])
    const items = buildMessageItems([handed, guided], new Set([234]))
    const works = items.filter(
      (i): i is Extract<MessageItem, { kind: "work" }> => i.kind === "work"
    )
    expect(works.map((w) => w.line ?? false)).toEqual([false, true])
    const { container } = draw(<WorkCard item={works[1]} />)
    expect(container.querySelector("[data-pa-work-card]")).toBeNull()
    expect(container.querySelector("[data-pa-work-line]")?.textContent).toBe(
      "Guided (into the running turn): Fix the cold start"
    )
    fireEvent.click(container.querySelector("[data-pa-card-line-open]")!)
    const sheet = document.querySelector("[data-pa-card-line-sheet]")!
    expect(sheet.querySelector("[data-pa-work-card]")).toBeTruthy()
    // What the guidance added, not what the work was handed first nor its
    // task card; not the envelope it went out in.
    expect(sheet.querySelector("[data-pa-owner-words]")?.textContent).toBe(
      "Make it natural and calm"
    )
    expect(sheet.textContent).toContain("Natural colours, room to breathe.")
    expect(sheet.textContent).not.toContain("codeg-handoff")
    expect(sheet.querySelector("[data-pa-task-strip]")).toBeNull()
    expect(sheet.querySelector('[data-pa-task-act="open"]')).toBeNull()
    // [Stop] on the work stays; no footer of time and copy.
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy()
    expect(
      document.querySelector('[data-pa-card-line-sheet] [aria-label="Copy"]')
    ).toBeNull()
  })

  it("shows a pull request round's contract, and nothing in place of what an older guidance added", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          handoff: {
            version: 2,
            delivered_version: 2,
            owner_excerpt: "Make the cold start fast",
            task_excerpt: null,
            notes: "Profile first.",
            sources: [],
            pending: false,
          },
        }),
      ],
    ])
    const open = (row: TimelineRow) => {
      const item: Extract<MessageItem, { kind: "work" }> = {
        kind: "work",
        key: `w${row.id}`,
        gap: "side",
        tail: true,
        quotesPrevious: false,
        row,
        line: true,
      }
      const { container } = draw(<WorkCard item={item} />)
      fireEvent.click(container.querySelector("[data-pa-card-line-open]")!)
      return document.querySelector("[data-pa-card-line-sheet]")!
    }
    const round = open({
      ...guided,
      data: {
        mode: "task",
        followup: true,
        excerpt: '<codeg-handoff dispatch="d234" version="2">…',
        handoff: {
          version: 2,
          owner_excerpt: null,
          task_excerpt: "Fix the failing checks",
          notes: null,
          sources: ["pr:7/round:1"],
        },
      },
    })
    expect(round.querySelector("[data-pa-followup-text]")?.textContent).toBe(
      "Follow-upFix the failing checks"
    )
    cleanup()
    const older = open({
      ...guided,
      data: {
        mode: "task",
        followup: true,
        excerpt: '<codeg-handoff dispatch="d234" version="2">…',
      },
    })
    // Sent before its card kept what it added: not the work's first
    // request in its place, nor the envelope.
    expect(older.querySelector("[data-pa-owner-words]")).toBeNull()
    expect(older.querySelector("[data-pa-followup-text]")).toBeNull()
    expect(older.textContent).not.toContain("codeg-handoff")
  })

  it("offers the board's next step on a follow-up drawn as a card, not in a line's bubble", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review", next: "merge_ready" }),
        }),
      ],
    ])
    const item = (line: boolean): Extract<MessageItem, { kind: "work" }> => ({
      kind: "work",
      key: "w2",
      gap: "side",
      tail: true,
      quotesPrevious: false,
      row: guided,
      line,
    })
    draw(<WorkCard item={item(false)} />)
    expect(
      document.querySelector('[data-pa-acceptance-go="merge"]')?.textContent
    ).toBe("Merge…")
    cleanup()
    const { container } = draw(<WorkCard item={item(true)} />)
    fireEvent.click(container.querySelector("[data-pa-card-line-open]")!)
    expect(document.querySelector("[data-pa-acceptance-go]")).toBeNull()
  })

  it("shows the words a follow-up sent, and why it did not go out", () => {
    pa.dispatchById = new Map([[234, dispatch()]])
    const said: TimelineRow = {
      ...guided,
      data: {
        mode: "task",
        followup: true,
        excerpt: "Also cover the empty state.",
        failed: true,
        error: "the task moved on",
      },
    }
    // One that never went out is a card of its turn's (laid out by step).
    const item: Extract<MessageItem, { kind: "work" }> = {
      kind: "work",
      key: "w2",
      gap: "side",
      tail: true,
      quotesPrevious: false,
      row: said,
      line: true,
    }
    const { container } = draw(<WorkCard item={item} />)
    fireEvent.click(container.querySelector("[data-pa-card-line-open]")!)
    const sheet = document.querySelector("[data-pa-card-line-sheet]")!
    expect(sheet.querySelector("[data-pa-followup-text]")?.textContent).toBe(
      "Follow-upAlso cover the empty state."
    )
    expect(sheet.querySelector("[data-pa-followup-error]")?.textContent).toBe(
      "the task moved on"
    )
  })

  it("draws news as a line, its report and how it stood then", () => {
    pa.dispatchById = new Map([[234, dispatch({ state: "review" })]])
    const [news] = buildMessageItems([
      result(5, { state: "review", excerpt: "Done." }),
    ]).filter(
      (i): i is Extract<MessageItem, { kind: "event" }> => i.kind === "event"
    )
    const { container } = draw(<EventCard item={{ ...news, line: true }} />)
    const line = container.querySelector("[data-pa-event-line-card='news']")!
    expect(line.textContent).toContain("Work report: Fix the cold start")
    expect(line.textContent).toContain("In review")
    expect(container.querySelector("[data-pa-event-card]")).toBeNull()
    fireEvent.click(line.querySelector("[data-pa-card-line-open]")!)
    const sheet = document.querySelector("[data-pa-card-line-sheet]")!
    expect(sheet.querySelector("[data-pa-event-card]")).toBeTruthy()
    // The report leads; the task's card is the work's own card's.
    expect(sheet.querySelector("[data-pa-report]")?.textContent).toBe("Done.")
    expect(sheet.querySelector("[data-pa-task-strip]")).toBeNull()
  })
})

describe("acceptance on the news (7.5)", () => {
  function events(rows: TimelineRow[]) {
    return buildMessageItems(rows).filter(
      (i): i is Extract<MessageItem, { kind: "event" }> => i.kind === "event"
    )
  }

  it("says code work in review is being checked, not ready to merge", () => {
    const [news] = events([result(1, { state: "review", ladder: "checking" })])
    const { container } = draw(<EventCard item={news} />, { zh: true })
    const chip = container.querySelector("[data-pa-work] [data-pa-ladder]")!
    expect(chip.textContent).toBe("检查中")
    expect(chip.className).toContain("text-sky-700")
  })

  it("shows a check's round, its verdict and its evidence rather than its whole text", () => {
    const [news] = events([
      result(1, {
        state: "completed",
        ladder: "done",
        mode: "session",
        check_for: 233,
        check_round: 2,
        verdict: "fail",
        evidence: "- evidence: a.txt:1 still says two",
        excerpt: "I read everything first. VERDICT: FAIL",
      }),
    ])
    expect(news.line).toBe(true)
    const { container } = draw(<EventCard item={news} />, { zh: true })
    // A line in the middle: the round, what of, what it found.
    const line = container.querySelector("[data-pa-card-line]")!
    expect(line.textContent).toContain("验收检查 · 第 2 轮：")
    expect(line.textContent).toContain("不通过")
    expect(container.querySelector("[data-pa-event-card]")).toBeNull()
    // Its card a click away.
    fireEvent.click(line.querySelector("[data-pa-card-line-open]")!)
    const sheet = document.querySelector("[data-pa-card-line-sheet]")!
    expect(sheet.querySelector("[data-pa-check-label]")?.textContent).toBe(
      "验收检查 · 第 2 轮"
    )
    expect(sheet.querySelector("[data-pa-verdict]")?.textContent).toBe("不通过")
    expect(sheet.textContent).toContain("a.txt:1 still says two")
    expect(sheet.textContent).not.toContain("I read everything first")
  })

  it("an interrupted check says its round and no verdict", () => {
    const [news] = events([
      result(1, {
        state: "interrupted",
        mode: "session",
        check_for: 233,
        check_round: 1,
        verdict: null,
        evidence: null,
      }),
    ])
    const { container } = draw(<EventCard item={news} />)
    fireEvent.click(container.querySelector("[data-pa-card-line-open]")!)
    const sheet = document.querySelector("[data-pa-card-line-sheet]")!
    expect(sheet.querySelector("[data-pa-check-label]")?.textContent).toBe(
      "Acceptance check"
    )
    expect(sheet.querySelector("[data-pa-verdict]")).toBeNull()
  })
})

describe("the acceptance on its work's head (A4)", () => {
  function chain(card: boolean, said: Record<string, unknown> = {}) {
    const head = result(20, { state: "review", ladder: "mergeable", ...said })
    const check: TimelineRow = {
      ...result(21, { check_for: 234, check_round: 1 }),
      kind: "dispatch",
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, mode: "session" },
    }
    const found: TimelineRow = {
      ...result(22, {}),
      dispatch_id: 235,
      data: {
        check_for: 234,
        check_round: 1,
        verdict: "pass",
        evidence: "- the title reads right",
      },
    }
    const accepted: TimelineRow = {
      ...result(24, {}),
      kind: "notice",
      dispatch_id: null,
      data: {
        notice: "acceptance",
        state: "acted",
        superseded: false,
        phase: "accepted",
        decided_by: "assistant",
        verdict: "pass",
        unchecked: false,
        dispatch_id: 234,
        round: 1,
      },
    }
    const items = buildMessageItems(
      card ? [head, check, found, accepted] : [head, check]
    )
    return items.find((i) => i.kind === "event") as Extract<
      MessageItem,
      { kind: "event" }
    >
  }

  it("says the check is under way, its round, and opens its session", () => {
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "checking", state: "review" })],
      [
        235,
        dispatch({
          id: 235,
          mode: "session",
          work_task_id: null,
          task: null,
          conversation_id: 50,
        }),
      ],
    ])
    const { container } = draw(<EventCard item={chain(false)} />)
    expect(
      container.querySelector("[data-pa-acceptance-checking]")!.textContent
    ).toBe("Being checked · round 1")
    fireEvent.click(
      container.querySelector("[data-pa-acceptance-session]") as Element
    )
    expect(usePersonalAgentUi.getState().work?.dispatchId).toBe(235)
  })

  it("carries what the check found, its evidence a click away, and the board's next step once accepted", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review", next: "merge_ready" }),
        }),
      ],
    ])
    const { container } = draw(<EventCard item={chain(true)} />)
    const fold = container.querySelector("[data-pa-acceptance-fold]")!
    expect(fold.querySelector('[data-pa-verdict="pass"]')).toBeTruthy()
    const evidence = fold.querySelector<HTMLElement>(
      "[data-pa-acceptance-evidence-text]"
    )!
    expect(evidence.textContent).toContain("the title reads right")
    expect(evidence.hidden).toBe(true)
    fireEvent.click(
      fold.querySelector("[data-pa-acceptance-evidence]") as Element
    )
    expect(evidence.hidden).toBe(false)
    // [Merge…]: with no board on the page, the work in the drawer.
    const go = container.querySelector(
      '[data-pa-acceptance-go="merge"]'
    ) as HTMLElement
    expect(go.textContent).toBe("Merge…")
    // The card's main button, first on its last band; nothing to stop.
    const band = go.closest("[data-pa-sheet-actions]")!
    expect(band.querySelector("button")).toBe(go)
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull()
    fireEvent.click(go)
    expect(usePersonalAgentUi.getState().work?.dispatchId).toBe(234)
    cleanup()
    // Read-only: said, no button.
    draw(<EventCard item={chain(true)} />, { readOnly: true })
    expect(document.querySelector("[data-pa-acceptance-go]")).toBeNull()
    cleanup()
    // Queued to merge: said so, nothing to press.
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review", next: "accepted_queued" }),
        }),
      ],
    ])
    draw(<EventCard item={chain(true)} />)
    expect(document.querySelector("[data-pa-acceptance-go]")).toBeNull()
    expect(
      document.querySelector('[data-pa-acceptance-next="accepted_queued"]')!
        .textContent
    ).toBe("Accepted — queued to merge")
    cleanup()
    // Merging: the board's own word on the strip, no step of its own.
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "merging",
          state: "review",
          task: facts({ status: "merging" }),
        }),
      ],
    ])
    draw(<EventCard item={chain(true)} />)
    expect(document.querySelector("[data-pa-acceptance-next]")).toBeNull()
  })

  it("says what the work reported as a row of its own, cut at a few lines, the acceptance's line apart", () => {
    usePersonalAgentUi.setState({ openResults: {} })
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "mergeable", state: "review" })],
      [
        235,
        dispatch({
          id: 235,
          mode: "session",
          work_task_id: null,
          task: null,
          conversation_id: 50,
        }),
      ],
    ])
    const { container } = draw(
      <EventCard
        item={chain(true, {
          gist: "The cold start is fixed.",
          excerpt: "The cold start is fixed.\n\nThe cache now warms first.",
        })}
      />
    )
    const fold = container.querySelector("[data-pa-acceptance-fold]")!
    const report = container.querySelector<HTMLElement>(
      "[data-pa-labeled-rows] [data-pa-result-text]"
    )!
    expect(report.textContent).toContain("Work report")
    // The whole of it, cut at a few lines: the way to the rest once cut.
    const text = report.querySelector("[data-pa-report]")!
    expect(text.textContent).toContain("The cache now warms first")
    expect(text.className).toContain("max-h-")
    expect(fold.querySelector("[data-pa-show-text]")).toBeNull()
    // The evidence opens in place: a chevron to the side, down once open.
    const evidence = fold.querySelector("[data-pa-acceptance-evidence]")!
    expect(evidence.querySelector(".lucide-chevron-right")).toBeTruthy()
    fireEvent.click(evidence)
    expect(evidence.querySelector(".lucide-chevron-down")).toBeTruthy()
    // The check's session opens elsewhere: an arrow out, not a chevron.
    const session = fold.querySelector("[data-pa-acceptance-session]")!
    expect(session.querySelector(".lucide-arrow-up-right")).toBeTruthy()
  })

  it("lets go of the work as its row waiting on the owner does: [Ignore] at the band's end is that row's", async () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "mergeable",
          state: "review",
          task: facts({ status: "review", next: "merge_ready" }),
        }),
      ],
    ])
    const waiting = {
      key: "task:7",
      bot_id: 4,
      thing: "task:7",
      today: null,
      item: null,
      routine: null,
      card_row_id: null,
      task: {
        id: 7,
        run_seq: 1,
        updated_at: "2026-11-10T10:05:00Z",
        dispatch_id: 234,
      },
      dismiss: "task:7@1762769100000",
    }
    const groups = (needs: unknown[]) => ({
      needs,
      suggestions: [],
      running: [],
      watch: [],
      next: [],
      done: [],
    })
    const read = (needs: unknown[]) =>
      usePersonalAgentActivity.setState({
        reads: {
          "4": { bot: 4, view: { groups: groups(needs) } as never, at: 1 },
        },
      })
    read([waiting])
    const { container } = draw(<EventCard item={chain(true)} />)
    const ignore = container.querySelector<HTMLElement>(
      "[data-pa-work-ignore]"
    )!
    // At the band's end, after the board's step.
    const band = ignore.closest("[data-pa-sheet-actions]")!
    expect(band.querySelector("button")?.textContent).toBe("Merge…")
    expect(ignore.textContent).toBe("Ignore")
    fireEvent.click(ignore)
    await waitFor(() =>
      expect(api.personalAgentActivityDismiss).toHaveBeenCalledWith(
        "task:7@1762769100000",
        { dispatchId: 234, watchId: null, at: "2026-11-10T10:05:00Z" }
      )
    )
    // Its news drawn as a line: the bubble has no [Ignore] — the work's own
    // card's.
    const line = draw(<EventCard item={{ ...chain(true), line: true }} />)
    fireEvent.click(line.container.querySelector("[data-pa-card-line-open]")!)
    expect(
      document.querySelector("[data-pa-card-line-sheet] [data-pa-work-ignore]")
    ).toBeNull()
    line.unmount()
    // Read again without it: nothing waits, no [Ignore].
    act(() => read([]))
    expect(container.querySelector("[data-pa-work-ignore]")).toBeNull()
    // The activity says the work was ignored as it stands: the buttons
    // folded under a line that says so, a click from showing again — and
    // folding again.
    act(() =>
      usePersonalAgentActivity.setState({
        reads: {
          "4": {
            bot: 4,
            view: { groups: groups([]), ignored_work: [234] } as never,
            at: 2,
          },
        },
      })
    )
    const folded = container.querySelector("[data-pa-ignored]")!
    expect(folded.querySelector("[data-pa-actions-unfold]")?.textContent).toBe(
      "IgnoredShow actions"
    )
    const merge = () =>
      container.querySelector('[data-pa-acceptance-go="merge"]')
    // Held, not shown: the task's details it opened stay open.
    expect(merge()?.closest(".hidden")).not.toBeNull()
    const held = merge()
    fireEvent.click(folded.querySelector("[data-pa-actions-unfold]")!)
    expect(merge()?.closest(".hidden")).toBeNull()
    // The same button, not drawn anew.
    expect(merge()).toBe(held)
    fireEvent.click(container.querySelector("[data-pa-actions-fold]")!)
    expect(container.querySelector("[data-pa-ignored]")).not.toBeNull()
    cleanup()
    // Read-only: none.
    read([waiting])
    draw(<EventCard item={chain(true)} />, { readOnly: true })
    expect(document.querySelector("[data-pa-work-ignore]")).toBeNull()
    usePersonalAgentActivity.setState({ reads: {} })
  })

  it("says what a round was accepted on from its card when its check is on another page", () => {
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "mergeable", state: "review" })],
    ])
    const items = buildMessageItems([
      result(20, { state: "review", ladder: "mergeable" }),
      {
        ...result(24, {}),
        kind: "notice",
        dispatch_id: null,
        data: {
          notice: "acceptance",
          state: "acted",
          superseded: false,
          phase: "accepted",
          decided_by: "assistant",
          verdict: "pass",
          unchecked: false,
          dispatch_id: 234,
          round: 2,
          check_dispatch_id: 235,
          evidence: "- it builds",
        },
      },
    ])
    const head = items.find((i) => i.kind === "event") as Extract<
      MessageItem,
      { kind: "event" }
    >
    const { container } = draw(<EventCard item={head} />)
    const fold = container.querySelector("[data-pa-acceptance-fold]")!
    expect(fold.querySelector("[data-pa-acceptance-checking]")).toBeNull()
    expect(fold.querySelector('[data-pa-verdict="pass"]')).toBeTruthy()
    expect(fold.querySelector("[data-pa-acceptance-evidence]")).toBeTruthy()
  })

  it("says a run that failed after an earlier one passed failed, not the earlier verdict", () => {
    pa.dispatchById = new Map([
      [234, dispatch({ ladder: "failed", state: "failed" })],
    ])
    const head = result(20, { state: "failed", ladder: "failed" })
    const found: TimelineRow = {
      ...result(22, {}),
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, verdict: "pass" },
    }
    const check: TimelineRow = {
      ...result(21, {}),
      kind: "dispatch",
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, mode: "session" },
    }
    const news = buildMessageItems([check, found, head]).find(
      (i): i is Extract<MessageItem, { kind: "event" }> =>
        i.kind === "event" && i.row.id === 20
    )!
    expect(news.acceptance?.result?.id).toBe(22)
    const { container } = draw(<EventCard item={{ ...news, line: true }} />)
    const line = container.querySelector("[data-pa-card-line]")!
    expect(line.textContent).toContain("Failed")
    expect(line.textContent).not.toContain("Passed")
  })

  it("says a task's revised run is in review, not the earlier run's verdict", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "waiting_you",
          state: "review",
          task: facts({ status: "review", run_seq: 2 }),
          acceptance: {
            round_id: 1,
            round: 1,
            state: "accepted",
            verdict: "pass",
            unchecked: false,
            decided_by: "assistant",
            check_dispatch_id: 235,
            current: false,
          },
        }),
      ],
    ])
    const head = result(20, { state: "review", ladder: "waiting_you" })
    const check: TimelineRow = {
      ...result(21, {}),
      kind: "dispatch",
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, mode: "session" },
    }
    const found: TimelineRow = {
      ...result(22, {}),
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, verdict: "pass" },
    }
    const news = buildMessageItems([check, found, head]).find(
      (i): i is Extract<MessageItem, { kind: "event" }> =>
        i.kind === "event" && i.row.id === 20
    )!
    const { container } = draw(<EventCard item={{ ...news, line: true }} />)
    const line = container.querySelector("[data-pa-card-line]")!
    expect(line.textContent).toContain("In review")
    expect(line.textContent).not.toContain("Passed")
  })

  it("says a new round is being checked on its news's line, not the last round's verdict, and offers nothing from the old acceptance", () => {
    pa.dispatchById = new Map([
      [
        234,
        dispatch({
          ladder: "checking",
          state: "review",
          task: facts({ status: "review", next: "review" }),
        }),
      ],
    ])
    const handed: TimelineRow = {
      ...result(19, {}),
      kind: "dispatch",
      data: { mode: "task", title: "Fix the cold start" },
    }
    const head = result(20, { state: "review", ladder: "mergeable" })
    const round = (id: number, dispatchId: number, n: number): TimelineRow => ({
      ...result(id, {}),
      kind: "dispatch",
      dispatch_id: dispatchId,
      data: { check_for: 234, check_round: n, mode: "session" },
    })
    const found: TimelineRow = {
      ...result(22, {}),
      dispatch_id: 235,
      data: { check_for: 234, check_round: 1, verdict: "pass" },
    }
    const accepted: TimelineRow = {
      ...result(24, {}),
      kind: "notice",
      dispatch_id: null,
      data: {
        notice: "acceptance",
        state: "acted",
        superseded: false,
        phase: "accepted",
        decided_by: "assistant",
        verdict: "pass",
        unchecked: false,
        dispatch_id: 234,
        round: 1,
        check_dispatch_id: 235,
      },
    }
    const items = buildMessageItems(
      [handed, head, round(21, 235, 1), found, accepted, round(25, 236, 2)],
      new Set([234])
    )
    const news = items.find(
      (i): i is Extract<MessageItem, { kind: "event" }> =>
        i.kind === "event" && i.row.id === 20
    )!
    // Drawn as a line (the work's own card above it).
    const { container } = draw(<EventCard item={{ ...news, line: true }} />)
    const line = container.querySelector("[data-pa-card-line]")!
    expect(line.textContent).toContain("Being checked · round 2")
    expect(line.textContent).not.toContain("Passed")
    fireEvent.click(line.querySelector("[data-pa-card-line-open]")!)
    expect(document.querySelector("[data-pa-acceptance-go]")).toBeNull()
  })
})
