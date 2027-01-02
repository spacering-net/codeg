import { useState, type ReactElement } from "react"
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  StaticConnectionStoreProvider,
  type ConnectionStoreApi,
} from "@/contexts/acp-connections-context"
import { EMPTY_ATTENTION_INDEX } from "@/lib/conversation-attention"
import {
  StaticWorkspaceActionsProvider,
  type WorkspaceActionsValue,
} from "@/contexts/workspace-context"
import {
  adaptTimelineTurn,
  type AdaptedContentPart,
} from "@/lib/adapters/ai-elements-adapter"
import type { Item } from "@/lib/agent-contract"
import { adaptLegacyTurn } from "@/lib/adapters/__fixtures__/legacy-turn"
import {
  MOCKUP_ADAPTER_TEXT,
  MOCKUP_ASSISTANT_TURN,
  fixtureLines,
  toolResult,
  toolUse,
} from "@/lib/activity/__fixtures__/mockup-turn"
import type { ToolApprovalMap } from "@/lib/activity/approval"
import type { ContentBlock, MessageTurn } from "@/lib/types"
import { CompletedTurnContent } from "../completed-turn-content"
import { ActivityLiveProvider } from "./activity-live-context"
import { resetDisclosureStore } from "./disclosure-store"

const STORE: ConnectionStoreApi = {
  getConnection: () => undefined,
  getConnectPending: () => undefined,
  getConnectError: () => undefined,
  getActiveKey: () => null,
  subscribeKey: () => () => {},
  subscribeActiveKey: () => () => {},
  getAttention: () => EMPTY_ATTENTION_INDEX,
  subscribeAttention: () => () => {},
}
const WORKSPACE = new Proxy(
  {},
  { get: () => () => {} }
) as unknown as WorkspaceActionsValue

function Round({
  parts,
  completed = true,
}: {
  parts: AdaptedContentPart[]
  completed?: boolean
}) {
  const [open, setOpen] = useState(true)
  return (
    <CompletedTurnContent
      parts={parts}
      durationMs={60000}
      completed={completed}
      currentRound
      roundOpen={open}
      onRoundOpenChange={setOpen}
    />
  )
}

function withProviders(
  ui: ReactElement,
  awaitingToolCallId: string | null = null,
  approvals: ToolApprovalMap = {}
) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StaticConnectionStoreProvider store={STORE}>
        <StaticWorkspaceActionsProvider value={WORKSPACE}>
          <ActivityLiveProvider
            value={{
              awaitingToolCallId,
              awaitingUser: awaitingToolCallId !== null,
              approvals,
            }}
          >
            {ui}
          </ActivityLiveProvider>
        </StaticWorkspaceActionsProvider>
      </StaticConnectionStoreProvider>
    </NextIntlClientProvider>
  )
}

function renderUi(
  ui: ReactElement,
  awaitingToolCallId: string | null = null,
  approvals: ToolApprovalMap = {}
) {
  return render(withProviders(ui, awaitingToolCallId, approvals))
}

function turn(blocks: ContentBlock[], id = "t"): MessageTurn {
  return {
    id,
    role: "assistant",
    timestamp: "2026-10-22T10:00:00Z",
    blocks: [...blocks, { type: "text", text: "Done." }],
  }
}

function parts(t: MessageTurn, live = false, inProgress?: string[]) {
  return adaptLegacyTurn(
    t,
    MOCKUP_ADAPTER_TEXT,
    live,
    inProgress ? new Set(inProgress) : undefined
  ).content
}

function rowOf(text: string | RegExp): HTMLElement {
  const row = screen.getAllByText(text)[0]!.closest("li")
  if (!row) throw new Error(`no row for ${String(text)}`)
  return row as HTMLElement
}

beforeEach(() => {
  resetDisclosureStore()
})

afterEach(() => {
  vi.useRealTimers()
})

describe("delegation row", () => {
  it("draws the hand-over and the wait for its result as rows of their own", () => {
    renderUi(<Round parts={parts(MOCKUP_ASSISTANT_TURN)} />)
    const row = rowOf("Codex")
    expect(within(row).getByText("#14be49e7")).toBeTruthy()
    expect(row.textContent).toContain("done · 1m 34s")
    expect(
      within(row).getByText(
        "Snapshot updated. 48/48 passing, no regressions in audit artifacts."
      )
    ).toBeTruthy()
    expect(
      within(row).getByRole("button", { name: /Open conversation/ })
    ).toBeTruthy()
    // The agent's check on the task, right after it.
    const wait = rowOf("Waiting for task #14be49e7 result")
    expect(row.nextElementSibling).toBe(wait)
    expect(wait.textContent).toContain("done · 1m 34s")
  })

  it("marks a check whose panel is open, so the rail can run beside it", () => {
    renderUi(<Round parts={parts(MOCKUP_ASSISTANT_TURN)} />)
    const wait = rowOf("Waiting for task #14be49e7 result")
    expect(wait).not.toHaveAttribute("data-body")
    fireEvent.click(within(wait).getAllByRole("button")[0]!)
    expect(wait).toHaveAttribute("data-body")
  })

  it("says the task on its title line, not on a line of its own", () => {
    renderUi(<Round parts={parts(MOCKUP_ASSISTANT_TURN)} />)
    const row = rowOf("Codex")
    const header = row.querySelector(":scope > div, :scope > button")!
    expect(
      within(header as HTMLElement).getByText(/^Update the stale snapshot/)
    ).toHaveClass("truncate")
  })

  it("counts the steps it took and draws one segment per step", () => {
    renderUi(<Round parts={parts(MOCKUP_ASSISTANT_TURN)} />)
    const row = rowOf("Codex")
    expect(within(row).getByText("· 5 steps")).toBeTruthy()
    expect(
      within(row).getByRole("img", { name: "5 steps, 1 failed" })
    ).toBeTruthy()
  })
})

describe("a folded turn", () => {
  const delegated = (id: string, taskId: string, status: string) => [
    toolUse(
      id,
      "mcp__codeg-mcp__delegate_to_agent",
      { agent_type: "codex", task: `Task ${taskId}` },
      { "codeg.delegation": { status, task_id: taskId } }
    ),
    toolResult(id, JSON.stringify({ task_id: taskId, status: "started" })),
  ]
  const checked = (id: string, report: Record<string, unknown>) => [
    toolUse(id, "mcp__codeg-mcp__get_delegation_status", {
      task_ids: [report.task_id],
    }),
    toolResult(id, JSON.stringify(report)),
  ]

  it("hides every step under its header, a check waiting on the user too", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            ...delegated("d1", "aaaa1111", "running"),
            ...checked("p1", {
              task_id: "aaaa1111",
              status: "running",
              blocked_on: { kind: "permission" },
            }),
            ...delegated("d2", "bbbb2222", "completed"),
            ...checked("p2", {
              task_id: "bbbb2222",
              status: "completed",
              text: "Done.",
            }),
          ])
        )}
      />
    )
    expect(screen.getAllByText(/^Waiting for task/)).toHaveLength(2)
    fireEvent.click(screen.getByRole("button", { name: "Activity" }))
    expect(screen.queryByText(/^Waiting for task/)).toBeNull()
    expect(screen.queryByText("#aaaa1111")).toBeNull()
    expect(document.querySelector(".activity-timeline")).toBeNull()
  })
})

describe("background task row", () => {
  it("names the task after the command that started it", () => {
    renderUi(<Round parts={parts(MOCKUP_ASSISTANT_TURN)} />)
    const row = rowOf("Task finished")
    expect(within(row).getByText("#beecec7d")).toBeTruthy()
    expect(
      within(row).getByText("Regenerate audit report · report.md written")
    ).toBeTruthy()
    expect(within(row).getByText("done")).toBeTruthy()
  })
})

describe("plan, plan-mode and feedback rows", () => {
  const WORKFLOW = turn([
    toolUse("p1", "TodoWrite", {
      todos: [
        { content: "Reproduce", status: "completed" },
        { content: "Fix the filter", status: "in_progress" },
        { content: "Regenerate", status: "pending" },
      ],
    }),
    toolResult("p1", "Todos have been modified successfully."),
    toolUse("p2", "mcp__codeg-mcp__check_user_feedback", {}),
    toolResult(
      "p2",
      '{"count":1,"feedback":[{"created_at":"2026-10-22T09:41:12Z","text":"Keep CSV working"}]}'
    ),
    toolUse("p3", "ExitPlanMode", { plan: "# Keep CSV working\n\n1. Map it" }),
    toolResult("p3", "User has approved your plan."),
  ])

  it("summarizes the plan by its current item", () => {
    renderUi(<Round parts={parts(WORKFLOW)} />)
    const row = rowOf("Updated plan")
    expect(within(row).getByText("Fix the filter")).toBeTruthy()
    expect(within(row).getByText("1/3")).toBeTruthy()
  })

  it("opens the user's feedback notes by default", () => {
    renderUi(<Round parts={parts(WORKFLOW)} />)
    const row = rowOf("1 feedback note")
    expect(within(row).getAllByText("Keep CSV working").length).toBe(2)
  })

  it("opens a submitted plan to the plan itself", () => {
    renderUi(<Round parts={parts(WORKFLOW)} />)
    const row = rowOf("Plan submitted")
    expect(within(row).getByText("Map it")).toBeTruthy()
  })
})

describe("agent row", () => {
  const AGENT = turn([
    toolUse("a1", "Agent", {
      description: "Find binding consumers",
      prompt: "Find every consumer of source_bindings.",
      subagent_type: "Explore",
    }),
    {
      type: "tool_result",
      tool_use_id: "a1",
      is_error: false,
      output_preview: "Only `report.py` assumes inactive bindings.",
      agent_stats: {
        agent_type: "Explore",
        status: "completed",
        total_duration_ms: 48000,
        tool_calls: [
          {
            tool_name: "Grep",
            input_preview: JSON.stringify({ pattern: "source_bindings" }),
            output_preview: "a.py:1:x",
            is_error: false,
          },
          {
            tool_name: "Read",
            input_preview: JSON.stringify({ file_path: "/r/report.py" }),
            output_preview: fixtureLines(3, "report.py"),
            is_error: false,
          },
        ],
      },
    },
  ])

  it("shows the prompt on its title line, the result's first line under it, and opens to its own steps", () => {
    renderUi(<Round parts={parts(AGENT)} />)
    const row = rowOf("Explore")
    const header = row.querySelector(":scope > button")!
    expect(within(row).getByText("Find binding consumers")).toBeTruthy()
    expect(
      within(row).getAllByText("Find every consumer of source_bindings.")
    ).toEqual([
      within(header as HTMLElement).getByText(
        "Find every consumer of source_bindings."
      ),
    ])
    expect(
      within(row).getByText("Only report.py assumes inactive bindings.")
    ).toBeTruthy()
    // Written like the reply's header: whole seconds.
    expect(within(row).getByText("48s")).toBeTruthy()
    expect(within(row).getByRole("img", { name: "2 steps" })).toBeTruthy()
    fireEvent.click(within(row).getAllByRole("button")[0]!)
    expect(within(row).getByText("Explored")).toBeTruthy()
  })
})

describe("waiting on the user", () => {
  it("marks the call a pending approval is about", () => {
    const LIVE = turn([toolUse("c1", "Bash", { command: "rm -rf build" })])
    renderUi(
      <Round parts={parts(LIVE, true, ["c1"])} completed={false} />,
      "c1"
    )
    const row = rowOf("rm -rf build")
    expect(row.getAttribute("data-status")).toBe("awaiting")
    expect(within(row).getByText("needs you")).toBeTruthy()
    expect(
      within(row).getByRole("img", { name: "Command, waiting for you" })
    ).toBeTruthy()
  })
})

describe("jumping to a failure", () => {
  it("opens the turn's first unrecovered failure from the header", () => {
    const FAILING = turn([
      toolUse("r1", "Read", { file_path: "/r/a.ts" }),
      toolResult("r1", "a"),
      toolUse("r2", "Read", { file_path: "/r/b.ts" }),
      toolResult("r2", "Permission denied", true),
    ])
    renderUi(<Round parts={parts(FAILING)} />)
    // Folded, and the failed read sits inside the Explored group.
    fireEvent.click(screen.getByRole("button", { name: "Activity" }))
    expect(screen.queryByText("Permission denied")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "1 failed" }))
    expect(screen.getByText("Permission denied")).toBeTruthy()
  })
})

describe("long replies", () => {
  function edits(count: number, failAt?: number): MessageTurn {
    const blocks: ContentBlock[] = []
    for (let i = 0; i < count; i++) {
      blocks.push(
        toolUse(`e${i}`, "Edit", {
          file_path: `/r/f${i}.ts`,
          old_string: "a",
          new_string: "b",
        })
      )
      blocks.push(
        i === failAt
          ? toolResult(`e${i}`, "String to replace not found", true)
          : toolResult(`e${i}`, "ok")
      )
    }
    return turn(blocks)
  }

  const spacers = (container: HTMLElement) =>
    container.querySelectorAll<HTMLElement>('li[data-marker="spacer"]')

  it("draws a giant reply a stretch at a time, the rest a scroll away", () => {
    const view = renderUi(<Round parts={parts(edits(200))} />)
    // Opened at its head: the rows near it, then one spacer as tall as the
    // rest, for the list to keep its height. No fold to click through.
    const drawn = screen.getAllByText("Edited")
    expect(drawn.length).toBeGreaterThan(0)
    expect(drawn.length).toBeLessThan(200)
    expect(rowOf("f0.ts")).toBeTruthy()
    expect(screen.queryByText("f199.ts")).toBeNull()
    expect(screen.queryByRole("button", { name: /more step/ })).toBeNull()
    const [after] = spacers(view.container)
    expect(after).toHaveAttribute("aria-hidden", "true")
    expect(Number.parseFloat(after!.style.height)).toBeGreaterThan(0)
  })

  it("draws a short reply whole", () => {
    const view = renderUi(<Round parts={parts(edits(40))} />)
    expect(screen.getAllByText("Edited")).toHaveLength(40)
    expect(spacers(view.container)).toHaveLength(0)
  })

  it("keeps drawing the rows that join a live reply resting at its end", () => {
    // At work on its latest call: no prose after it yet, which would be one
    // more row on the rail.
    const running = (count: number): MessageTurn => {
      const done = edits(count)
      return { ...done, blocks: done.blocks.slice(0, -1) }
    }
    const live = (count: number) => (
      <Round parts={parts(running(count), true)} completed={false} />
    )
    const view = renderUi(live(150))
    expect(screen.getAllByText("Edited").length).toBeLessThan(150)
    expect(screen.queryByText("f0.ts")).toBeNull()
    const late = rowOf("f149.ts")
    view.rerender(withProviders(live(151)))
    expect(rowOf("f150.ts")).toBeTruthy()
    // The rows that stay are the same rows, not drawn again.
    expect(rowOf("f149.ts")).toBe(late)
  })

  it("draws a failure far down the reply when the header points to it", async () => {
    renderUi(<Round parts={parts(edits(200, 150))} />)
    expect(screen.queryByText("f150.ts")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "1 failed" }))
    await waitFor(() => expect(rowOf("f150.ts")).toBeTruthy())
  })
})

describe("long runs of commands", () => {
  function commands(count: number, failAt?: number): MessageTurn {
    const blocks: ContentBlock[] = []
    for (let i = 0; i < count; i++) {
      blocks.push(toolUse(`c${i}`, "Bash", { command: `npm run task${i}` }))
      blocks.push(
        i === failAt
          ? toolResult(`c${i}`, "npm ERR! missing script", true)
          : toolResult(`c${i}`, "ok")
      )
    }
    return turn(blocks)
  }

  it("draws a long group's members a stretch at a time", () => {
    // Still at it: the group stays open as it grows.
    const running = commands(150)
    const live = { ...running, blocks: running.blocks.slice(0, -1) }
    const view = renderUi(<Round parts={parts(live, true)} completed={false} />)
    const drawn = view.container.querySelectorAll(
      'li.activity-child[data-step-key^="tool:c"]'
    )
    expect(drawn.length).toBeGreaterThan(0)
    expect(drawn.length).toBeLessThan(150)
    // Live, it rests on its newest members.
    expect(screen.getByText("npm run task149")).toBeTruthy()
    expect(screen.queryByText("npm run task0")).toBeNull()
    expect(
      view.container.querySelectorAll('li.activity-child[data-marker="spacer"]')
    ).toHaveLength(1)
  })

  it("draws a group's failed first member when the header points to it", async () => {
    // Live, its members rest on the newest; the first shares the group's key.
    const running = commands(150, 0)
    const live = { ...running, blocks: running.blocks.slice(0, -1) }
    renderUi(<Round parts={parts(live, true)} completed={false} />)
    expect(screen.queryByText("npm run task0")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "1 failed" }))
    await waitFor(() => expect(screen.getByText("npm run task0")).toBeTruthy())
  })

  it("draws a failed member far down a folded group when the header points to it", async () => {
    renderUi(<Round parts={parts(commands(150, 120))} />)
    expect(screen.queryByText("npm run task120")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "1 failed" }))
    await waitFor(() =>
      expect(screen.getByText("npm run task120")).toBeTruthy()
    )
  })
})

describe("running clock", () => {
  it("shows how long a command has run once it passes ten seconds", () => {
    vi.useFakeTimers()
    const LIVE = turn([toolUse("c1", "Bash", { command: "pnpm build" })])
    renderUi(<Round parts={parts(LIVE, true, ["c1"])} completed={false} />)
    const row = rowOf("pnpm build")
    expect(within(row).queryByText(/^0:/)).toBeNull()
    act(() => {
      vi.advanceTimersByTime(12_000)
    })
    expect(within(row).getByText("0:12")).toBeTruthy()
  })
})

describe("approval chips", () => {
  const record = (toolCallId: string, optionKind: string) => ({
    tool_call_id: toolCallId,
    option_kind: optionKind,
    option_name: "Allow",
    origin: "user",
    decided_at: "2026-10-22T09:41:12Z",
  })

  it("draws a reopened conversation's approval on the call's row", () => {
    const REOPENED = turn([
      toolUse(
        "c1",
        "Bash",
        { command: "git commit -am wip" },
        {
          "codeg.approval": {
            option_kind: "allow_always",
            option_name: "Yes, and don't ask again for git commands",
            origin: "chat_channel",
            decided_at: "2026-10-22T09:41:12Z",
          },
        }
      ),
      toolResult("c1", "[main 1a2b3c4] wip"),
    ])
    renderUi(<Round parts={parts(REOPENED)} />)
    const chip = within(rowOf("git commit -am wip")).getByText("always allowed")
    expect(chip.getAttribute("title")).toMatch(
      /^Yes, and don't ask again for git commands · via a chat channel · /
    )
  })

  it("draws the live connection's answer, which the history has yet to carry", () => {
    const LIVE = turn([
      toolUse("c1", "Bash", { command: "pnpm build" }),
      toolResult("c1", "built"),
    ])
    renderUi(<Round parts={parts(LIVE)} />, null, {
      c1: record("c1", "allow_once"),
    })
    expect(within(rowOf("pnpm build")).getByText("approved once")).toBeTruthy()
  })

  it("says a declined call was declined, once", () => {
    const DECLINED = turn([
      toolUse("c1", "Bash", { command: "rm -rf build" }),
      toolResult("c1", "Error: tool call was not run", true),
    ])
    renderUi(<Round parts={parts(DECLINED)} />, null, {
      c1: record("c1", "reject_once"),
    })
    const row = rowOf("rm -rf build")
    expect(row.getAttribute("data-status")).toBe("rejected")
    expect(within(row).getAllByText("declined")).toHaveLength(1)
  })

  it("says that nobody was there to answer, whatever became of the call", () => {
    const REFUSED = turn([
      toolUse("c1", "Bash", { command: "rm -rf build" }),
      toolResult("c1", "Error: tool call was not run", true),
    ])
    renderUi(<Round parts={parts(REFUSED)} />, null, {
      c1: { ...record("c1", "reject_once"), origin: "unattended" },
    })
    const row = within(rowOf("rm -rf build"))
    const chip = row.getByText("no one answered, declined")
    expect(chip.getAttribute("title")).toContain("after 10 minutes")
  })

  it("says that a call was approved as its parent's would be", () => {
    const ALLOWED = turn([
      toolUse("c1", "Bash", { command: "pnpm build" }),
      toolResult("c1", "built"),
    ])
    renderUi(<Round parts={parts(ALLOWED)} />, null, {
      c1: { ...record("c1", "allow_once"), origin: "parent" },
    })
    const chip = within(rowOf("pnpm build")).getByText("approved once")
    expect(chip.getAttribute("title")).toContain(
      "as in the session that started it"
    )
  })

  it("says that the agent's own reviewer decided, and why", () => {
    const REVIEWED = turn([
      toolUse("c1", "Bash", { command: "pnpm build" }),
      toolResult("c1", "built"),
      { type: "text", text: "And now:" },
      toolUse("c2", "Bash", { command: "rm -rf build" }),
      toolResult("c2", "Error: tool call was not run", true),
    ])
    const review = (toolCallId: string, optionKind: string) => ({
      ...record(toolCallId, optionKind),
      option_name: "Risk: low",
      origin: "auto_review",
    })
    renderUi(<Round parts={parts(REVIEWED)} />, null, {
      c1: review("c1", "allow_once"),
      c2: review("c2", "reject_once"),
    })
    const chip = within(rowOf("pnpm build")).getByText("auto-approved")
    expect(chip.getAttribute("title")).toMatch(/^Risk: low · /)
    // The row says "declined"; the chip, that it was not the user.
    expect(
      within(rowOf("rm -rf build")).getByText("auto-review declined")
    ).toBeTruthy()
  })

  it("marks an approved call inside an opened group", () => {
    const RUN = turn([
      toolUse("c1", "Bash", { command: "pnpm lint" }),
      toolResult("c1", "ok"),
      toolUse("c2", "Bash", { command: "pnpm test" }),
      toolResult("c2", "ok"),
    ])
    renderUi(<Round parts={parts(RUN)} />, null, {
      c2: record("c2", "allow_once"),
    })
    fireEvent.click(screen.getByRole("button", { name: /Ran 2 commands/ }))
    expect(within(rowOf("pnpm test")).getByText("approved once")).toBeTruthy()
    expect(within(rowOf("pnpm lint")).queryByText("approved once")).toBeNull()
  })
})

describe("Claude Code's monitors and sandbox network requests", () => {
  const record = (toolCallId: string, optionKind: string) => ({
    tool_call_id: toolCallId,
    option_kind: optionKind,
    option_name: optionKind.startsWith("reject") ? "No" : "Yes",
    origin: "user",
    decided_at: "2026-10-28T09:41:12Z",
  })
  // Claude Code 2.1.310's result for a started Monitor, verbatim.
  const STARTED =
    "Monitor started (task bttyx34fg, expires in 5m unless the source ends first; you get one notice at expiry — re-arm if you still need the watch). You will be notified on each event. Keep working — do not poll or sleep. Events may arrive while you are waiting for the user — an event is not their reply."

  it("draws a monitor as one, by its task, apart from the commands", () => {
    const RUN = turn([
      toolUse("c1", "Bash", { command: "pnpm build" }),
      toolResult("c1", "built"),
      toolUse("m1", "Monitor", {
        command: "tail -f build.log | grep --line-buffered ERROR",
        description: "Build errors",
      }),
      toolResult("m1", STARTED),
      toolUse("c2", "Bash", { command: "pnpm test" }),
      toolResult("c2", "ok"),
    ])
    renderUi(<Round parts={parts(RUN)} />)
    // Not one of the commands around it.
    expect(screen.queryByRole("button", { name: /Ran 2 commands/ })).toBeNull()
    expect(screen.queryByRole("button", { name: /Ran 3 commands/ })).toBeNull()
    const row = rowOf("Build errors")
    expect(within(row).getByText("Monitor")).toBeTruthy()
    expect(within(row).getByText("background · #bttyx34fg")).toBeTruthy()
    fireEvent.click(within(row).getAllByRole("button")[0]!)
    expect(
      within(row).getByText("tail -f build.log | grep --line-buffered ERROR")
    ).toBeTruthy()
    expect(within(row).getByText("$")).toBeTruthy()
    expect(
      within(row).getByText("Watching in background · bttyx34fg")
    ).toBeTruthy()
    // The CLI's instructions to the model are not the reader's output.
    expect(within(row).queryByText(/do not poll or sleep/)).toBeNull()
  })

  it("shows a WebSocket monitor's socket, not a command line", () => {
    const RUN = turn([
      toolUse("m1", "Monitor", {
        ws: { url: "wss://ci.example.com/events" },
        description: "CI events",
      }),
      toolResult("m1", STARTED),
    ])
    renderUi(<Round parts={parts(RUN)} />)
    const row = rowOf("CI events")
    expect(within(row).getByText("background · #bttyx34fg")).toBeTruthy()
    fireEvent.click(within(row).getAllByRole("button")[0]!)
    expect(within(row).getByText("wss://ci.example.com/events")).toBeTruthy()
    expect(within(row).queryByText("$")).toBeNull()
  })

  it("names a declined network request's host, and opens to nothing", () => {
    const DECLINED = turn([
      toolUse("n1", "SandboxNetworkAccess", { host: "example.com" }),
      toolResult("n1", "", true),
    ])
    renderUi(<Round parts={parts(DECLINED)} />, null, {
      n1: record("n1", "reject_once"),
    })
    const row = rowOf("Network access")
    expect(row.getAttribute("data-status")).toBe("rejected")
    expect(within(row).getByText("example.com")).toBeTruthy()
    expect(within(row).getAllByText("declined")).toHaveLength(1)
    // Its one argument is on its line already: no panel of arguments.
    expect(within(row).queryByText(/"host"/)).toBeNull()
    expect(row.querySelector("[aria-expanded]")).toBeNull()
  })

  it("names an allowed network request's host", () => {
    const ALLOWED = turn([
      toolUse("n1", "SandboxNetworkAccess", { host: "registry.npmjs.org" }),
      toolResult("n1", ""),
    ])
    renderUi(<Round parts={parts(ALLOWED)} />, null, {
      n1: record("n1", "allow_once"),
    })
    const row = rowOf("Network access")
    expect(row.getAttribute("data-status")).toBe("succeeded")
    expect(within(row).getByText("registry.npmjs.org")).toBeTruthy()
    expect(within(row).getByText("approved once")).toBeTruthy()
  })
})

describe("Codex's sleep", () => {
  const sleep = (output: string) =>
    turn([
      toolUse("s1", "sleep", { duration_ms: 20000 }),
      toolResult("s1", output),
    ])

  it("names its length, and opens to nothing once it ran its time", () => {
    renderUi(
      <Round
        parts={parts(sleep("Wall time: 20.0 seconds\nSleep completed."))}
      />
    )
    const row = rowOf("Wait")
    expect(row.getAttribute("data-status")).toBe("succeeded")
    expect(within(row).getByText("20s")).toBeTruthy()
    expect(row.querySelector("[aria-expanded]")).toBeNull()
  })

  it("opens to why it woke early", () => {
    renderUi(
      <Round
        parts={parts(
          sleep("Wall time: 2.8 seconds\nSleep interrupted by new input.")
        )}
      />
    )
    const row = rowOf("Wait")
    fireEvent.click(within(row).getAllByRole("button")[0]!)
    expect(
      within(row).getByText("Sleep interrupted by new input.")
    ).toBeTruthy()
    expect(within(row).queryByText(/duration_ms/)).toBeNull()
  })

  it("reads as interrupted when the user stopped it", () => {
    renderUi(<Round parts={parts(sleep("aborted by user after 2.8s"))} />)
    expect(rowOf("Wait").getAttribute("data-status")).toBe("cancelled")
  })
})

describe("a command group in a reply being written", () => {
  const LIVE = turn([
    toolUse("c1", "Bash", { command: "pnpm lint" }),
    toolResult("c1", "ok"),
    toolUse("c2", "Bash", { command: "pnpm test\npnpm build" }),
    toolResult("c2", "ok"),
    toolUse("c3", "Bash", { command: "rm -rf build" }),
  ])

  it("lists every command, one row each, and folds once the reply is done", () => {
    const { rerender } = renderUi(
      <Round parts={parts(LIVE, true, ["c3"])} completed={false} />
    )
    const group = rowOf("Running 3 commands")
    const members = group.querySelectorAll(".activity-child[data-step-key]")
    expect([...members].map((m) => m.getAttribute("data-step-key"))).toEqual([
      "tool:c1",
      "tool:c2",
      "tool:c3",
    ])
    expect(within(rowOf("pnpm lint")).getByText("Command")).toBeTruthy()
    expect(rowOf("pnpm test").getAttribute("data-status")).toBe("succeeded")
    expect(rowOf("rm -rf build").getAttribute("data-status")).toBe("running")

    rerender(withProviders(<Round parts={parts(LIVE)} />, null))
    expect(
      screen.getByRole("button", { name: /Ran 3 commands/ })
    ).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByText("pnpm lint")).toBeNull()
  })

  it("stays as the reader left it, open or folded", () => {
    const { rerender } = renderUi(
      <Round parts={parts(LIVE, true, ["c3"])} completed={false} />
    )
    // Folded by hand while it runs, it stays folded.
    fireEvent.click(screen.getByRole("button", { name: /Running 3 commands/ }))
    expect(screen.queryByText("pnpm lint")).toBeNull()
    // Opened again, it stays open once the reply is done.
    fireEvent.click(screen.getByRole("button", { name: /Running 3 commands/ }))
    rerender(withProviders(<Round parts={parts(LIVE)} />, null))
    expect(screen.getByText("pnpm lint")).toBeTruthy()
  })

  describe("once the reply moves past it", () => {
    const live = (blocks: ContentBlock[]): MessageTurn => ({
      id: "t-fold",
      role: "assistant",
      timestamp: "2026-10-23T10:00:00Z",
      blocks,
    })
    const DONE = [
      toolUse("c1", "Bash", { command: "pnpm lint" }),
      toolResult("c1", "ok"),
      toolUse("c2", "Bash", { command: "pnpm test" }),
      toolResult("c2", "ok"),
    ]
    const READ = toolUse("r1", "Read", { file_path: "/r/a.ts" })
    // The group's own header, not the row at the foot of its members.
    const header = () =>
      screen.getByRole("button", { name: /^(Ran|Running) 2 commands/ })

    it("folds by itself when the next step comes", () => {
      const view = renderUi(
        <Round parts={parts(live(DONE), true)} completed={false} />
      )
      // Its commands done but still the reply's last row: the next command
      // may join it.
      expect(header()).toHaveAttribute("aria-expanded", "true")

      view.rerender(
        withProviders(
          <Round
            parts={parts(live([...DONE, READ]), true, ["r1"])}
            completed={false}
          />
        )
      )
      expect(header()).toHaveAttribute("aria-expanded", "false")
      expect(screen.queryByText("pnpm lint")).toBeNull()
    })

    it("folds by itself when the answer starts under it", () => {
      const view = renderUi(
        <Round
          parts={parts(live([...DONE, { type: "text", text: " " }]), true)}
          completed={false}
        />
      )
      // Blank text is no answer yet.
      expect(header()).toHaveAttribute("aria-expanded", "true")

      view.rerender(
        withProviders(
          <Round
            parts={parts(
              live([...DONE, { type: "text", text: "Both pass." }]),
              true
            )}
            completed={false}
          />
        )
      )
      expect(header()).toHaveAttribute("aria-expanded", "false")
    })

    it("stays open while one of its commands still runs", () => {
      renderUi(
        <Round
          parts={parts(
            live([
              ...DONE.slice(0, 3),
              { type: "text", text: "While that runs…" },
              READ,
            ]),
            true,
            ["c2", "r1"]
          )}
          completed={false}
        />
      )
      expect(header()).toHaveAttribute("aria-expanded", "true")
    })

    it("stays open once the reader has opened it", () => {
      const view = renderUi(
        <Round parts={parts(live(DONE), true)} completed={false} />
      )
      fireEvent.click(header())
      fireEvent.click(header())
      view.rerender(
        withProviders(
          <Round
            parts={parts(live([...DONE, READ]), true, ["r1"])}
            completed={false}
          />
        )
      )
      expect(header()).toHaveAttribute("aria-expanded", "true")
      expect(screen.getByText("pnpm lint")).toBeTruthy()
      // Ended, its members end on the row that folds it.
      expect(
        screen.getByRole("button", { name: "Collapse 2 commands" })
      ).toBeTruthy()
    })

    it("turns at the foot of its commands until the reply moves past it", () => {
      // Its commands done but the group still the reply's last row: the next
      // command may join it, so its foot keeps turning rather than flicking
      // to the fold row and back between commands.
      const footOf = () =>
        document.querySelector<HTMLElement>(
          '.activity-children > li[data-marker="working"], .activity-children > li[data-marker="foot"]'
        )
      const view = renderUi(
        <Round parts={parts(live(DONE), true)} completed={false} />
      )
      expect(footOf()).toHaveAttribute("data-marker", "working")
      // Waiting on the user — a question elsewhere — nothing is at work: the
      // fold row instead.
      view.rerender(
        withProviders(
          <Round parts={parts(live(DONE), true)} completed={false} />,
          "question-elsewhere"
        )
      )
      expect(footOf()).toHaveAttribute("data-marker", "foot")
    })

    it("slides its members shut, and lets them go once the slide has run", () => {
      // jsdom runs no animations: report the slide the stylesheet starts.
      const computed = window.getComputedStyle
      const spy = vi
        .spyOn(window, "getComputedStyle")
        .mockImplementation((element, pseudo) =>
          element.classList.contains("activity-detail-shut")
            ? ({
                animationName: "activity-detail-shut",
                animationDuration: "0.24s",
              } as CSSStyleDeclaration)
            : computed(element, pseudo)
        )
      try {
        const view = renderUi(
          <Round parts={parts(live(DONE), true)} completed={false} />
        )
        view.rerender(
          withProviders(
            <Round
              parts={parts(live([...DONE, READ]), true, ["r1"])}
              completed={false}
            />
          )
        )
        expect(header()).toHaveAttribute("aria-expanded", "false")
        const panel = view.container.querySelector(".activity-detail-shut")!
        expect(panel).toBeTruthy()
        expect(within(panel as HTMLElement).getByText("pnpm lint")).toBeTruthy()
        // The rail still runs beside it while it slides.
        expect(rowOf("Ran 2 commands")).toHaveAttribute("data-body", "")
        // A member's own animation ending is not the slide's.
        fireEvent.animationEnd(rowOf("pnpm lint"))
        expect(screen.getByText("pnpm lint")).toBeTruthy()

        fireEvent.animationEnd(panel)
        expect(screen.queryByText("pnpm lint")).toBeNull()
        expect(rowOf("Ran 2 commands")).not.toHaveAttribute("data-body")
      } finally {
        spy.mockRestore()
      }
    })

    it("folds at once when the reader closes it", () => {
      const spy = vi.spyOn(window, "getComputedStyle")
      try {
        renderUi(<Round parts={parts(live(DONE), true)} completed={false} />)
        fireEvent.click(header())
        expect(screen.queryByText("pnpm lint")).toBeNull()
        expect(document.querySelector(".activity-detail-shut")).toBeNull()
      } finally {
        spy.mockRestore()
      }
    })

    describe("with a command moved to the background still running in it", () => {
      // codex-acp moves a long command to the background and never settles
      // the call that launched it: the command runs on, its own row saying
      // so, while the reply goes on past the group — and after it is done.
      const BACKGROUNDED: ContentBlock[] = [
        toolUse("c1", "Bash", { command: "pnpm lint" }),
        toolResult("c1", "ok"),
        {
          ...toolUse(
            "c2",
            "Bash",
            { command: "pnpm test" },
            { jetbrains: { air: { asyncTasks: { backgrounded: true } } } }
          ),
          status: "in_progress",
        } as ContentBlock,
      ]
      const THOUGHT: ContentBlock = {
        type: "thinking",
        text: "**Considering design options**",
      }
      /** The last of the group's members: the turning ring or the fold. */
      const footOf = () =>
        document.querySelector<HTMLElement>(
          '.activity-children > li[data-marker="working"], .activity-children > li[data-marker="foot"]'
        )
      const fold = () =>
        screen.getByRole("button", { name: "Collapse 2 commands" })

      it("ends its members on the row that folds it, not the turning ring", () => {
        renderUi(
          <Round
            parts={parts(live([...BACKGROUNDED, THOUGHT]), true)}
            completed={false}
          />
        )
        // Still running, it stays open, and its header says one runs.
        expect(header()).toHaveAttribute("aria-expanded", "true")
        expect(header()).toHaveAccessibleName(/^Running 2 commands/)
        const member = rowOf("pnpm test")
        expect(member).toHaveAttribute("data-status", "running")
        expect(within(member).getByText("background · #bg-c2")).toBeTruthy()
        // A step follows it: no command joins it now.
        expect(footOf()).toHaveAttribute("data-marker", "foot")
        expect(within(footOf()!).getByRole("button")).toBe(fold())
        expect(
          document.querySelector('.activity-children > [data-marker="working"]')
        ).toBeNull()
      })

      it("takes the running command in with the rest when it folds", () => {
        renderUi(
          <Round
            parts={parts(live([...BACKGROUNDED, THOUGHT]), true)}
            completed={false}
          />
        )
        fireEvent.click(fold())
        expect(header()).toHaveAttribute("aria-expanded", "false")
        expect(screen.queryByText("pnpm lint")).toBeNull()
        expect(screen.queryByText("pnpm test")).toBeNull()
        expect(document.querySelector(".activity-children")).toBeNull()
        // Its header still says one of them runs.
        expect(rowOf("Running 2 commands")).toHaveAttribute(
          "data-status",
          "running"
        )
      })

      it("turns at its foot while it is still the reply's last row; folded, shows nothing under its header", () => {
        // Nothing after it yet: the next command may join it.
        renderUi(
          <Round parts={parts(live(BACKGROUNDED), true)} completed={false} />
        )
        expect(footOf()).toHaveAttribute("data-marker", "working")
        fireEvent.click(header())
        expect(screen.queryByText("pnpm test")).toBeNull()
        expect(screen.queryByText("pnpm lint")).toBeNull()
      })

      it("keeps the command in the group once the reply is done, even as its last row", () => {
        for (const blocks of [
          [...BACKGROUNDED, THOUGHT, { type: "text", text: "Done." }],
          BACKGROUNDED,
        ] as ContentBlock[][]) {
          const view = renderUi(<Round parts={parts(live(blocks))} />)
          // Folded by the reply being done, nothing under its header.
          expect(header()).toHaveAttribute("aria-expanded", "false")
          expect(screen.queryByText("pnpm test")).toBeNull()
          // Opened, its members end on the fold, the command running in it.
          fireEvent.click(header())
          expect(rowOf("pnpm test")).toHaveAttribute("data-status", "running")
          expect(footOf()).toHaveAttribute("data-marker", "foot")
          view.unmount()
          resetDisclosureStore()
        }
      })
    })
  })

  it("folded, keeps the member that needs the user inside", () => {
    renderUi(
      <Round parts={parts(LIVE, true, ["c3"])} completed={false} />,
      "c3"
    )
    const header = screen.getByRole("button", { name: /Running 3 commands/ })
    fireEvent.click(header)
    const group = rowOf("Running 3 commands")
    expect(group.getAttribute("data-status")).toBe("awaiting")
    expect(screen.queryByText("rm -rf build")).toBeNull()
    expect(screen.queryByText("pnpm lint")).toBeNull()
  })
})

describe("checks on several delegations in a reply being written", () => {
  const live = (blocks: ContentBlock[]): MessageTurn => ({
    id: "t-checks",
    role: "assistant",
    timestamp: "2026-10-23T10:00:00Z",
    blocks,
  })
  const TASKS = ["aaaa1111", "bbbb2222"]
  const CHECK = toolUse("p1", "mcp__codeg-mcp__get_delegation_status", {
    task_ids: TASKS,
  })
  const DONE = toolResult(
    "p1",
    JSON.stringify({
      tasks: TASKS.map((task_id) => ({
        task_id,
        status: "completed",
        text: `Report ${task_id}`,
      })),
    })
  )
  const READ = toolUse("r1", "Read", { file_path: "/r/a.ts" })
  const header = () =>
    screen.getByRole("button", { name: /results of 2 tasks/ })
  const member = (taskId: string) =>
    screen.queryByText(`Waiting for task #${taskId} result`)
  const footOf = () =>
    document.querySelector<HTMLElement>(
      '.activity-children > li[data-marker="working"], .activity-children > li[data-marker="foot"]'
    )

  it("lists its tasks while they are checked, then folds by itself once the reply moves past", () => {
    const view = renderUi(
      <Round parts={parts(live([CHECK]), true, ["p1"])} completed={false} />
    )
    expect(header()).toHaveAttribute("aria-expanded", "true")
    expect(header()).toHaveTextContent("Waiting for results of 2 tasks")
    expect(member("aaaa1111")).toBeTruthy()
    expect(member("bbbb2222")).toBeTruthy()
    expect(footOf()).toHaveAttribute("data-marker", "working")

    view.rerender(
      withProviders(
        <Round
          parts={parts(live([CHECK, DONE, READ]), true, ["r1"])}
          completed={false}
        />
      )
    )
    expect(header()).toHaveAttribute("aria-expanded", "false")
    expect(header()).toHaveTextContent("Waited for results of 2 tasks")
    expect(within(rowOf(/results of 2 tasks/)).getByText("done")).toBeTruthy()
    expect(member("aaaa1111")).toBeNull()
  })

  it("stays open while its checks are still out, the reply gone on past it", () => {
    renderUi(
      <Round
        parts={parts(live([CHECK, READ]), true, ["p1", "r1"])}
        completed={false}
      />
    )
    expect(header()).toHaveAttribute("aria-expanded", "true")
    expect(member("aaaa1111")).toBeTruthy()
    // Nothing joins it now: its members end on the row that folds it.
    expect(footOf()).toHaveAttribute("data-marker", "foot")
  })

  it("folded by hand while the checks run, stays folded with nothing under it, and still says how they ended", () => {
    const view = renderUi(
      <Round parts={parts(live([CHECK]), true, ["p1"])} completed={false} />
    )
    fireEvent.click(header())
    expect(header()).toHaveAttribute("aria-expanded", "false")
    expect(member("aaaa1111")).toBeNull()
    expect(rowOf(/results of 2 tasks/)).toHaveAttribute(
      "data-status",
      "running"
    )

    view.rerender(
      withProviders(
        <Round parts={parts(live([CHECK, DONE]), true)} completed={false} />
      )
    )
    expect(header()).toHaveAttribute("aria-expanded", "false")
    expect(header()).toHaveTextContent("Waited for results of 2 tasks")
    expect(rowOf(/results of 2 tasks/)).toHaveAttribute(
      "data-status",
      "succeeded"
    )
    expect(member("aaaa1111")).toBeNull()
  })

  it("stays open once the reader has opened it", () => {
    const view = renderUi(
      <Round parts={parts(live([CHECK]), true, ["p1"])} completed={false} />
    )
    // Folded, then opened again by hand.
    fireEvent.click(header())
    fireEvent.click(header())
    view.rerender(
      withProviders(<Round parts={parts(live([CHECK, DONE, READ]))} />)
    )
    expect(header()).toHaveAttribute("aria-expanded", "true")
    expect(member("bbbb2222")).toBeTruthy()
  })

  it("goes with the turn when the turn folds, and comes back as it was", () => {
    renderUi(
      <Round parts={parts(live([CHECK]), true, ["p1"])} completed={false} />
    )
    fireEvent.click(screen.getByRole("button", { name: "Working" }))
    expect(
      screen.queryByRole("button", { name: /results of 2 tasks/ })
    ).toBeNull()
    expect(member("aaaa1111")).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "Working" }))
    expect(header()).toHaveAttribute("aria-expanded", "true")
    expect(member("aaaa1111")).toBeTruthy()
  })
})

describe("an exploration group in a reply being written", () => {
  const live = (blocks: ContentBlock[]): MessageTurn => ({
    id: "t-explore",
    role: "assistant",
    timestamp: "2026-10-23T10:00:00Z",
    blocks,
  })
  // Two reads made together, the second still going.
  const READS: ContentBlock[] = [
    toolUse("r1", "Read", { file_path: "/r/a.ts" }),
    toolResult("r1", "a"),
    toolUse("r2", "Read", { file_path: "/r/b.ts" }),
  ]
  const header = () => screen.getByRole("button", { name: /^Exploring/ })
  // A member's row: the group's own carries its first member's key.
  const read = (id: string) =>
    document.querySelector<HTMLElement>(
      `li.activity-child[data-step-key="tool:${id}"]`
    )
  const footOf = () =>
    document.querySelector<HTMLElement>(
      '.activity-children > li[data-marker="working"], .activity-children > li[data-marker="foot"]'
    )

  it("draws nothing under its folded header while it is the reply's last row", () => {
    renderUi(<Round parts={parts(live(READS), true)} completed={false} />)
    expect(header()).toHaveAttribute("aria-expanded", "false")
    expect(read("r2")).toBeNull()
    expect(read("r1")).toBeNull()
    fireEvent.click(header())
    expect(read("r2")).toHaveAttribute("data-status", "running")
    expect(footOf()).toHaveAttribute("data-marker", "working")
  })

  it("keeps a read still going inside once the reply has moved past it", () => {
    // A command made alongside the reads follows them.
    renderUi(
      <Round
        parts={parts(
          live([...READS, toolUse("c9", "Bash", { command: "pnpm test" })]),
          true
        )}
        completed={false}
      />
    )
    expect(header()).toHaveAttribute("aria-expanded", "false")
    expect(read("r2")).toBeNull()
    // Opened, its members end on the fold: nothing joins it now.
    fireEvent.click(header())
    expect(read("r2")).toHaveAttribute("data-status", "running")
    expect(footOf()).toHaveAttribute("data-marker", "foot")
  })
})

describe("a failed command", () => {
  const live = (blocks: ContentBlock[]): MessageTurn => ({
    id: "t-failed",
    role: "assistant",
    timestamp: "2026-10-23T10:00:00Z",
    blocks,
  })
  const FAILED = [
    toolUse("c1", "Bash", { command: "pnpm lint" }),
    toolResult("c1", "ok"),
    toolUse("c2", "Bash", { command: "pnpm test" }),
    toolResult(
      "c2",
      "1 failed, 47 passed\n[terminal exited: exit code: 1]",
      true
    ),
  ]
  const READ = toolUse("r1", "Read", { file_path: "/r/a.ts" })
  const group = () =>
    screen.getByRole("button", { name: /^(Ran|Running) 2 commands/ })

  it("stays folded on its own while the reply is written, and once it is done", () => {
    const LONE = [
      toolUse("c1", "Bash", { command: "pnpm build" }),
      toolResult("c1", "Type error\n[terminal exited: exit code: 2]", true),
    ]
    const view = renderUi(
      <Round
        parts={parts(live([...LONE, READ]), true, ["r1"])}
        completed={false}
      />
    )
    const row = rowOf("pnpm build")
    expect(row.getAttribute("data-status")).toBe("failed")
    expect(within(row).getByText("exit 2")).toBeTruthy()
    expect(within(row).getByRole("button")).toHaveAttribute(
      "aria-expanded",
      "false"
    )
    expect(screen.queryByText(/Type error/)).toBeNull()
    view.rerender(withProviders(<Round parts={parts(turn([...LONE, READ]))} />))
    expect(within(rowOf("pnpm build")).getByRole("button")).toHaveAttribute(
      "aria-expanded",
      "false"
    )
    expect(screen.queryByText(/Type error/)).toBeNull()
  })

  it("keeps its group open no longer than a passing one while the reply is written", () => {
    const view = renderUi(
      <Round parts={parts(live(FAILED), true)} completed={false} />
    )
    // Still the reply's last row: listed, the failed member folded in it.
    expect(group()).toHaveAttribute("aria-expanded", "true")
    expect(within(rowOf("pnpm test")).getByText("exit 1")).toBeTruthy()
    expect(screen.queryByText(/1 failed, 47 passed/)).toBeNull()
    // The reply moves past it: it folds, failure and all.
    view.rerender(
      withProviders(
        <Round
          parts={parts(live([...FAILED, READ]), true, ["r1"])}
          completed={false}
        />
      )
    )
    expect(group()).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByText("pnpm test")).toBeNull()
    // Its header still counts the failure, in red.
    expect(within(group()).getByText("1 failed")).toHaveClass(
      "text-tone-danger"
    )
  })

  it("leaves its group folded in a reply read back from history", () => {
    renderUi(<Round parts={parts(turn(FAILED))} />)
    expect(group()).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByText("pnpm test")).toBeNull()
  })
})

describe("the foot of a live reply", () => {
  const LIVE = turn([
    toolUse("c1", "Bash", { command: "pnpm lint" }),
    toolResult("c1", "ok"),
    toolUse("r1", "Read", { file_path: "/r/a.ts" }),
  ])
  const footOf = () =>
    document.querySelector<HTMLElement>(".activity-timeline")!
      .lastElementChild as HTMLElement
  const working = () => document.querySelectorAll('[data-marker="working"]')

  it("turns at the foot of the steps the answer is being written beneath, the reply's one turning mark", () => {
    // The answer has started under the steps: the ring at their foot still
    // turns, and nothing turns under the answer.
    renderUi(<Round parts={parts(LIVE, true, ["r1"])} completed={false} />)
    // Still being written: a character at a time, each its own span.
    expect(
      screen.getByText(
        (_, element) =>
          element?.textContent === "Done." &&
          ![...element.children].some((child) => child.textContent === "Done.")
      )
    ).toBeTruthy()
    expect(footOf()).toHaveAttribute("data-marker", "working")
    expect(footOf().querySelector(".animate-spin")).toBeTruthy()
    expect(working()).toHaveLength(1)
  })

  it("rests on the fold row while the agent waits on the user", () => {
    renderUi(
      <Round parts={parts(LIVE, true, ["r1"])} completed={false} />,
      "r1"
    )
    expect(footOf()).toHaveAttribute("data-marker", "foot")
    console.log("FOOTTEXT", JSON.stringify(footOf().textContent))
    expect(
      within(footOf()).getByRole("button", { name: "Collapse 2 steps" })
    ).toBeTruthy()
    expect(working()).toHaveLength(0)
  })

  it("gives way to the turning mark under the reply once the steps fold", () => {
    renderUi(<Round parts={parts(LIVE, true, ["r1"])} completed={false} />)
    fireEvent.click(screen.getByRole("button", { name: "Working" }))
    expect(document.querySelector(".activity-timeline > li")).toBeNull()
    expect(working()).toHaveLength(1)
    expect(working()[0]!.querySelector(".animate-spin")).toBeTruthy()
    // Unfolded, the foot of the rail takes it back.
    fireEvent.click(screen.getByRole("button", { name: "Working" }))
    expect(footOf()).toHaveAttribute("data-marker", "working")
    expect(working()).toHaveLength(1)
  })
})

describe("a reply's rail while it is written", () => {
  const live = (blocks: ContentBlock[]): MessageTurn => ({
    id: "t-rail",
    role: "assistant",
    timestamp: "2026-10-23T10:00:00Z",
    blocks,
  })
  const C1 = [
    toolUse("c1", "Bash", { command: "pnpm lint" }),
    toolResult("c1", "ok"),
  ]
  const C2 = [
    toolUse("c2", "Bash", { command: "pnpm test" }),
    toolResult("c2", "ok"),
  ]
  const C3 = [toolUse("c3", "Bash", { command: "pnpm build" })]
  const READ = [toolUse("r1", "Read", { file_path: "/r/a.ts" })]
  const marked = (li: Element) =>
    [
      li.hasAttribute("data-rail-enter") && "enter",
      li.hasAttribute("data-rail-extend") && "extend",
    ]
      .filter(Boolean)
      .join(" ")

  it("grows down to each step and group member that joins it", async () => {
    const view = renderUi(
      <Round parts={parts(live([...C1, ...C2]), true)} completed={false} />
    )
    const list = view.container.querySelector(".activity-timeline")!
    const group = rowOf("Ran 2 commands")
    expect(marked(group)).toBe("")

    // A member joins the open group, above the foot its members end on: its
    // rail runs down to the foot, the member before keeps its own.
    view.rerender(
      withProviders(
        <Round
          parts={parts(live([...C1, ...C2, ...C3]), true, ["c3"])}
          completed={false}
        />
      )
    )
    await act(async () => {})
    expect(marked(rowOf("pnpm test"))).toBe("")
    expect(marked(rowOf("pnpm build"))).toBe("enter")
    expect(marked(rowOf("pnpm lint"))).toBe("")
    const members = rowOf("pnpm build").parentElement!
    expect(members.lastElementChild).toHaveAttribute("data-marker", "working")
    expect(rowOf("pnpm build").nextElementSibling).toBe(
      members.lastElementChild
    )

    // A step joins the reply, above the turning ring the rail runs down to.
    view.rerender(
      withProviders(
        <Round
          parts={parts(live([...C1, ...C2, ...C3, ...READ]), true, [
            "c3",
            "r1",
          ])}
          completed={false}
        />
      )
    )
    await act(async () => {})
    const read = rowOf(/a\.ts/)
    expect(marked(read)).toBe("enter")
    expect(marked(rowOf("Running 3 commands"))).toBe("")
    expect(list.lastElementChild).toHaveAttribute("data-marker", "working")
    expect(read.nextElementSibling).toBe(list.lastElementChild)

    // Done, the marks go: nothing replays in history.
    view.rerender(
      withProviders(
        <Round parts={parts(live([...C1, ...C2, ...C3, ...READ]))} />
      )
    )
    expect(view.container.querySelector("[data-rail-enter]")).toBeNull()
    expect(view.container.querySelector("[data-rail-extend]")).toBeNull()
  })
})

describe("file rows", () => {
  it("draw the file they read, write or edit a step lighter than their verb", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("r1", "Read", { file_path: "/repo/src/read.ts" }),
            toolResult("r1", "1→export {}"),
            { type: "text", text: "Now the new file." },
            toolUse("w1", "Write", {
              file_path: "/repo/src/made.ts",
              content: "export const a = 1\n",
            }),
            toolResult("w1", "ok"),
            { type: "text", text: "And the edit." },
            toolUse("e1", "Edit", {
              file_path: "/repo/src/changed.ts",
              old_string: "a",
              new_string: "b",
            }),
            toolResult("e1", "ok"),
          ])
        )}
      />
    )

    expect(screen.getByText("/repo/src/read.ts")).toHaveClass(
      "text-activity-secondary"
    )
    for (const name of ["made.ts", "changed.ts"]) {
      const label = screen.getByText(name)
      expect(label).not.toHaveClass("text-foreground")
      expect(label.parentElement).toHaveClass("text-activity-secondary")
    }
  })
})

describe("command row", () => {
  it("draws its label and its command line in one ink, like a description", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("c1", "Bash", { command: "pnpm lint" }),
            toolResult("c1", "ok"),
            { type: "text", text: "Now the tests." },
            toolUse("c2", "Bash", {
              command: "pnpm test",
              description: "Run the tests",
            }),
            toolResult("c2", "ok"),
          ])
        )}
      />
    )

    expect(screen.getByText("pnpm lint")).toHaveClass("text-activity-secondary")
    expect(screen.getByText("Run the tests")).toHaveClass(
      "text-activity-secondary"
    )
    for (const label of screen.getAllByText("Command")) {
      expect(label).toHaveClass("text-activity-secondary", "font-medium")
    }
  })

  it("darkens its words on hover or focus, as the fold row does", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("c1", "Bash", {
              command: "pnpm test",
              description: "Run the tests",
            }),
            toolResult("c1", "ok"),
          ])
        )}
      />
    )

    // `.activity-row-toggle` (globals.css) takes the secondary ink inside the
    // header that opens the row to the foreground.
    const header = screen.getByText("Run the tests").closest("button")!
    expect(header).toHaveAttribute("aria-expanded")
    expect(header).toHaveClass("activity-row-toggle")
    expect(within(header).getByText("Command")).toHaveClass(
      "text-activity-secondary"
    )
    // So does the grey glyph in its ring, the row's marker beside it.
    const marker = header.parentElement!.querySelector(
      ":scope > .activity-marker"
    )!
    expect(marker.querySelector("svg")).toHaveAttribute("data-quiet")
  })
})

describe("skill and to-do rows", () => {
  it("set the label and what follows it in one ink", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("s1", "Skill", { skill: "brainstorming" }),
            toolResult("s1", "ok"),
            { type: "text", text: "Now the plan." },
            toolUse("k1", "TaskCreate", { subject: "Fix the login form" }),
            toolResult("k1", "ok"),
          ])
        )}
      />
    )
    for (const text of [
      "Skill",
      "brainstorming",
      "Updated todos",
      "Fix the login form",
    ]) {
      expect(screen.getByText(text)).toHaveClass("text-activity-secondary")
    }
  })
})

describe("a command's exit", () => {
  const EXITS = [
    toolUse("n1", "Bash", { command: "rg -n source_bindings web/lib" }),
    toolResult("n1", "Exit code 1", true),
    { type: "text", text: "Nothing reads it there." },
    toolUse("n2", "Bash", { command: "pyhton x.py" }),
    toolResult(
      "n2",
      "Exit code 127\n(eval):1: command not found: pyhton",
      true
    ),
    { type: "text", text: "Wrong name." },
    toolUse("n3", "Bash", { command: "node crawl.js" }),
    toolResult("n3", "Exit code 137", true),
    { type: "text", text: "It was killed." },
  ] satisfies ContentBlock[]

  it("settles one that answered the command as done, saying the answer", () => {
    renderUi(<Round parts={parts(turn(EXITS))} />)
    const row = rowOf("rg -n source_bindings web/lib")
    expect(row).toHaveAttribute("data-status", "succeeded")
    const figure = within(row).getByText("no matches")
    expect(figure).toHaveAttribute("title", "exit 1")
    expect(figure).not.toHaveClass("text-tone-danger")
    // Not counted with the failures in the reply's header.
    expect(screen.getByText("2 failed")).toBeTruthy()
  })

  it("says a failure in the words its code stands for, the code on hover", () => {
    renderUi(<Round parts={parts(turn(EXITS))} />)
    const missing = rowOf("pyhton x.py")
    expect(missing).toHaveAttribute("data-status", "failed")
    const word = within(missing).getByText("command not found")
    expect(word).toHaveClass("text-tone-danger")
    expect(word).toHaveAttribute("title", "exit 127")
    expect(
      within(rowOf("node crawl.js")).getByText("killed · SIGKILL")
    ).toHaveAttribute("title", "exit 137")
  })
})

describe("a row's figure", () => {
  it("takes the room past the label, which does not grow", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("e1", "Edit", {
              file_path: "/repo/src/changed.ts",
              old_string: "a",
              new_string: "b\nc",
            }),
            toolResult("e1", "ok"),
            { type: "text", text: "Then the lint." },
            toolUse("c1", "Bash", { command: "pnpm lint" }),
            toolResult("c1", "ok"),
          ])
        )}
      />
    )
    // The dashed line to the figure is the figure's own (globals.css), so
    // it is drawn only where there is a figure to reach.
    const edit = within(rowOf("changed.ts")).getAllByRole("button")[0]!
    const figure = edit.querySelector(".activity-figure")!
    expect(figure).toHaveClass("grow", "justify-end")
    expect(figure.previousElementSibling).not.toHaveClass("flex-1")
    // A command with nothing to count leaves its figure empty: no line.
    const command = within(rowOf("pnpm lint")).getAllByRole("button")[0]!
    expect(command.querySelector(".activity-figure")).toBeEmptyDOMElement()
  })
})

describe("an MCP server's sign-in link", () => {
  const url =
    "https://auth.example.test/authorize?state=a%2Bb&code_challenge=x_y&redirect_uri=http%3A%2F%2F127.0.0.1%3A43127%2Fcallback"
  /** The call waiting on the sign-in, and the notice the agent raised under
   *  it with the link (Kimi's MCP OAuth). */
  function signInParts(): AdaptedContentPart[] {
    const items: Item[] = [
      {
        id: "oauth",
        turn_id: "t",
        status: "in_progress",
        type: "tool_call",
        name: "mcp__notion__authenticate",
        canonical: "mcp",
        input: {},
      },
      {
        id: "oauth-link",
        turn_id: "t",
        parent_id: "oauth",
        status: "completed",
        type: "notice",
        severity: "info",
        text: `Open this URL in your browser to authorize "notion": ${url}`,
      },
    ]
    const [message] = adaptTimelineTurn(
      { key: "t", turn: { turn_id: "t", attempt: 1 }, items, live: true },
      { text: MOCKUP_ADAPTER_TEXT }
    )
    return message?.content ?? []
  }

  it("offers the full URL and opens it only on an explicit click", () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null)
    try {
      renderUi(<Round parts={signInParts()} completed={false} />)
      const link = screen.getByRole("link", { name: url })
      expect(link).toHaveAttribute("href", url)
      expect(open).not.toHaveBeenCalled()
      fireEvent.click(link)
      expect(open).toHaveBeenCalledExactlyOnceWith(url, "_blank", "noreferrer")
    } finally {
      open.mockRestore()
    }
  })

  it("reports native opener failure without leaking its error and allows retry", async () => {
    const platform = await import("@/lib/platform")
    const opener = vi
      .spyOn(platform, "openUrl")
      .mockRejectedValueOnce(new Error("private authorization parameters"))
      .mockResolvedValueOnce()
    vi.stubGlobal("__TAURI_INTERNALS__", {})
    try {
      renderUi(<Round parts={signInParts()} completed={false} />)
      const link = screen.getByRole("link", { name: url })
      expect(opener).not.toHaveBeenCalled()
      await act(async () => {
        fireEvent.click(link)
      })
      expect(opener).toHaveBeenLastCalledWith(url)
      expect(screen.getByText(/Could not open the browser/)).toBeInTheDocument()
      expect(
        screen.queryByText(/private authorization parameters/)
      ).not.toBeInTheDocument()
      expect(link).toHaveAttribute("href", url)
      await act(async () => {
        fireEvent.click(link)
      })
      expect(opener).toHaveBeenCalledTimes(2)
      expect(
        screen.queryByText(/Could not open the browser/)
      ).not.toBeInTheDocument()
    } finally {
      opener.mockRestore()
      vi.unstubAllGlobals()
    }
  })

  it("never exposes a link from ordinary MCP output", () => {
    renderUi(
      <Round
        parts={parts(
          turn([
            toolUse("ordinary", "mcp__notion__fetch", {}),
            toolResult(
              "ordinary",
              `Open this URL in your browser to authorize "notion":\n\n${url}`
            ),
          ])
        )}
      />
    )
    expect(screen.queryByRole("link", { name: url })).not.toBeInTheDocument()
  })
})
