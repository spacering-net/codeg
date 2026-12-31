import { act, render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactElement } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  openFilePreview: vi.fn(),
  stopCollabAgent: vi.fn(async () => {}),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceActions: () => ({ openFilePreview: mocks.openFilePreview }),
}))

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  stopCollabAgent: mocks.stopCollabAgent,
}))

import enMessages from "@/i18n/messages/en.json"
import {
  StaticConnectionStoreProvider,
  type ConnectionState,
  type ConnectionStoreApi,
} from "@/contexts/acp-connections-context"
import { EMPTY_ATTENTION_INDEX } from "@/lib/conversation-attention"
import { collabAgentFixture } from "@/lib/collab-test-fixtures"
import type { LiveRuns } from "@/lib/live-runs"
import type { AsyncTaskRecord } from "@/lib/types"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { COLLAB_OP_KEY } from "@/lib/collab-tool"
import type { AgentType } from "@/lib/types"
import { SessionViewerHostContext } from "./session-viewer-host-context"
import { TurnAgentProvider } from "./turn-agent-context"
import { LiveRunsChip, LiveRunsGroups } from "./live-runs-chip"

const m = enMessages.Folder.chat

function task(overrides: Partial<AsyncTaskRecord> = {}): AsyncTaskRecord {
  return {
    task_id: "t1",
    name: "pnpm test",
    task_type: "shell",
    description: "pnpm test --watch",
    show_in_transcript: false,
    can_stop: true,
    state: "running",
    ...overrides,
  }
}

function runs(overrides: Partial<LiveRuns> = {}): LiveRuns {
  const base: Omit<LiveRuns, "count"> = {
    tasks: [task()],
    subagents: [
      {
        key: "bg:a1",
        part: null,
        background: true,
        description: "Survey the runners",
        startedAt: null,
      },
    ],
    agents: [collabAgentFixture()],
    ...overrides,
  }
  return {
    ...base,
    count: base.tasks.length + base.subagents.length + base.agents.length,
  }
}

function store(
  connections: Record<string, Partial<ConnectionState>> = {}
): ConnectionStoreApi {
  return {
    getConnection: (key) => connections[key] as ConnectionState | undefined,
    getConnectPending: () => undefined,
    getConnectError: () => undefined,
    getActiveKey: () => null,
    subscribeKey: () => () => {},
    subscribeActiveKey: () => () => {},
    getAttention: () => EMPTY_ATTENTION_INDEX,
    subscribeAttention: () => () => {},
  }
}

function renderChip(ui: ReactElement, connectionStore = store()) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StaticConnectionStoreProvider store={connectionStore}>
        {ui}
      </StaticConnectionStoreProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  mocks.openFilePreview.mockReset()
  mocks.stopCollabAgent.mockClear()
})

describe("LiveRunsChip", () => {
  it("says how many are running, every row counted", () => {
    renderChip(<LiveRunsChip runs={runs()} interactive />)
    expect(screen.getByRole("button", { name: "3 running" })).toBeVisible()
  })

  it("opens the list, a group per kind headed by what it holds", async () => {
    renderChip(
      <LiveRunsChip
        runs={runs()}
        interactive
        agentName="Claude"
        onStopAsyncTask={vi.fn()}
      />
    )
    await userEvent.click(screen.getByRole("button", { name: "3 running" }))
    const list = await screen.findByRole("dialog")
    const headings = within(list)
      .getAllByRole("heading")
      .map((h) => h.textContent)
    expect(headings).toEqual([
      `${m.asyncTasks.title}1`,
      `${m.subAgentOverlay.title}1`,
      `${m.liveRuns.groupAgents}1`,
    ])
    expect(within(list).getByText("pnpm test")).toBeVisible()
    // A background sub-agent whose card isn't loaded: the producer's words.
    expect(within(list).getByText("Survey the runners")).toBeVisible()
    expect(within(list).getByText(m.liveRuns.background)).toBeVisible()
    // An agent it started: by its name, with what it was asked.
    expect(within(list).getByTestId("collab-agent-row")).toHaveTextContent(
      "testsFix the failing tests"
    )
    expect(
      within(list).getAllByRole("button", { name: m.asyncTasks.stop })
    ).toHaveLength(1)
  })

  it("leaves out the groups with nothing in them", async () => {
    renderChip(
      <LiveRunsChip runs={runs({ subagents: [], agents: [] })} interactive />
    )
    await userEvent.click(screen.getByRole("button", { name: "1 running" }))
    const list = await screen.findByRole("dialog")
    expect(within(list).getAllByRole("heading")).toHaveLength(1)
  })

  it("stops a task, and keeps the stop on its way through closing the list", async () => {
    let resolveStop: (stopped: boolean) => void = () => {}
    const onStop = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveStop = resolve
        })
    )
    renderChip(
      <LiveRunsChip runs={runs()} interactive onStopAsyncTask={onStop} />
    )
    const chip = screen.getByRole("button", { name: "3 running" })
    await userEvent.click(chip)
    await userEvent.click(
      await screen.findByRole("button", { name: m.asyncTasks.stop })
    )
    expect(onStop).toHaveBeenCalledWith("t1")

    // Closed and opened again before the adapter answered: no second stop.
    await userEvent.keyboard("{Escape}")
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    await userEvent.click(chip)
    expect(
      await screen.findByRole("button", { name: m.asyncTasks.stop })
    ).toBeDisabled()

    // The adapter declined: the button comes back, to try again.
    await act(async () => {
      resolveStop(false)
    })
    expect(
      screen.getByRole("button", { name: m.asyncTasks.stop })
    ).toBeEnabled()
  })

  it("offers no stop without a live connection to send it on", async () => {
    renderChip(<LiveRunsChip runs={runs()} interactive />)
    await userEvent.click(screen.getByRole("button", { name: "3 running" }))
    await screen.findByRole("dialog")
    expect(
      screen.queryByRole("button", { name: m.asyncTasks.stop })
    ).not.toBeInTheDocument()
  })

  it("stops every task that can be stopped at once", async () => {
    const settle = new Map<string, (stopped: boolean) => void>()
    const onStop = vi.fn(
      (taskId: string) =>
        new Promise<boolean>((resolve) => settle.set(taskId, resolve))
    )
    renderChip(
      <LiveRunsChip
        runs={runs({
          tasks: [
            task(),
            task({ task_id: "t2", name: "pnpm dev" }),
            task({ task_id: "t3", name: "watch CI", can_stop: false }),
          ],
          subagents: [],
          agents: [],
        })}
        interactive
        onStopAsyncTask={onStop}
      />
    )
    await userEvent.click(screen.getByRole("button", { name: "3 running" }))
    await userEvent.click(
      await screen.findByRole("button", { name: m.liveRuns.stopAll })
    )
    expect(onStop.mock.calls).toEqual([["t1"], ["t2"]])
    // Each row waits for its own answer.
    const rows = () =>
      screen.getAllByRole("button", { name: m.asyncTasks.stop })
    expect(rows()).toHaveLength(2)
    rows().forEach((stop) => expect(stop).toBeDisabled())
    expect(
      screen.getByRole("button", { name: m.liveRuns.stopAll })
    ).toBeDisabled()

    // One the agent declined can be tried again, without the other.
    await act(async () => {
      settle.get("t2")?.(false)
    })
    expect(rows()[0]).toBeDisabled()
    expect(rows()[1]).toBeEnabled()
    await userEvent.click(
      screen.getByRole("button", { name: m.liveRuns.stopAll })
    )
    expect(onStop.mock.calls).toEqual([["t1"], ["t2"], ["t2"]])
  })

  it("offers to stop all only from two tasks that can be stopped", async () => {
    renderChip(
      <LiveRunsChip
        runs={runs({
          tasks: [task(), task({ task_id: "t2", can_stop: false })],
          subagents: [],
          agents: [],
        })}
        interactive
        onStopAsyncTask={vi.fn()}
      />
    )
    await userEvent.click(screen.getByRole("button", { name: "2 running" }))
    await screen.findByRole("dialog")
    expect(
      screen.queryByRole("button", { name: m.liveRuns.stopAll })
    ).not.toBeInTheDocument()
  })

  it("marks the chip while an agent it started waits on the user", () => {
    renderChip(
      <LiveRunsChip
        runs={runs({
          agents: [collabAgentFixture({ status: "waiting_for_user" })],
        })}
        interactive
      />
    )
    expect(
      screen.getByRole("button", {
        name: `3 running · ${m.liveRuns.awaiting}`,
      })
    ).toBeVisible()
  })

  it("opens an agent's conversation, and stops one without the list's connection", async () => {
    const open = vi.fn()
    renderChip(
      <SessionViewerHostContext.Provider value={{ open }}>
        <LiveRunsChip runs={runs({ tasks: [], subagents: [] })} interactive />
      </SessionViewerHostContext.Provider>
    )
    const chip = screen.getByRole("button", { name: "1 running" })
    await userEvent.click(chip)
    await userEvent.click(
      await screen.findByRole("button", { name: "Stop tests" })
    )
    expect(mocks.stopCollabAgent).toHaveBeenCalledExactlyOnceWith(7)

    await userEvent.click(screen.getByText("Fix the failing tests"))
    expect(open).toHaveBeenCalledWith({ kind: "collab", conversationId: 7 })
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
  })

  it("closes the list and stops answering while the row slides away", async () => {
    const { rerender } = renderChip(<LiveRunsChip runs={runs()} interactive />)
    await userEvent.click(screen.getByRole("button", { name: "3 running" }))
    expect(await screen.findByRole("dialog")).toBeVisible()
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <StaticConnectionStoreProvider store={store()}>
          <LiveRunsChip runs={runs()} interactive={false} />
        </StaticConnectionStoreProvider>
      </NextIntlClientProvider>
    )
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument()
    expect(screen.getByRole("button", { name: "3 running" })).toBeDisabled()
  })

  it("pauses elapsed ticks while mounted inside a hidden tab host", () => {
    vi.useFakeTimers()
    try {
      vi.setSystemTime(new Date("2026-12-09T12:00:10Z"))
      const startedAt = Date.now() - 10_000
      const listRuns = runs({
        tasks: [],
        agents: [],
        subagents: [
          {
            key: "bg:a1",
            part: null,
            background: true,
            description: "Survey the runners",
            startedAt,
          },
        ],
      })
      const tree = (hidden: boolean) => (
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <StaticConnectionStoreProvider store={store()}>
            <OverlayHostHiddenProvider hidden={hidden}>
              <LiveRunsGroups
                runs={listRuns}
                stopping={new Set()}
                onStopAgent={vi.fn()}
                onNavigate={vi.fn()}
              />
            </OverlayHostHiddenProvider>
          </StaticConnectionStoreProvider>
        </NextIntlClientProvider>
      )

      const { rerender } = render(tree(false))
      expect(screen.getByText(/10s/)).toBeVisible()

      rerender(tree(true))
      act(() => vi.advanceTimersByTime(5_000))
      // Frozen while hidden: no timer tick runs for an invisible tab.
      expect(screen.getByText(/10s/)).toBeInTheDocument()

      rerender(tree(false))
      expect(screen.getByText(/15s/)).toBeVisible()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe("LiveRunsGroups: collab sub-agent ops", () => {
  const CHILD = "019a1cf0-5aaa-7bbb-8ccc-0123456789ab"
  // A running codex / TRAE CLI `wait` on one child, as the live stream
  // classifies it (`isCodexCollabInput`).
  const waitPart: AdaptedToolCallPart = {
    type: "tool-call",
    toolCallId: "call-wait",
    toolName: "collab_agent",
    input: JSON.stringify({
      prompt: "",
      senderThreadId: "t-main",
      receiverThreadIds: [CHILD],
      agentsStates: { [CHILD]: { status: "running", message: null } },
      status: "inProgress",
      [COLLAB_OP_KEY]: "wait_agent",
    }),
    state: "input-available",
  }

  function renderGroups(agentType: AgentType, open = vi.fn()) {
    const onNavigate = vi.fn()
    renderChip(
      <TurnAgentProvider value={{ agentType, conversationId: 1 }}>
        <SessionViewerHostContext.Provider value={{ open }}>
          <LiveRunsGroups
            runs={runs({
              tasks: [],
              agents: [],
              subagents: [
                {
                  key: "fg:call-wait",
                  part: waitPart,
                  background: false,
                  description: null,
                  startedAt: null,
                },
              ],
            })}
            stopping={new Set()}
            onStopAgent={vi.fn()}
            onNavigate={onNavigate}
          />
        </SessionViewerHostContext.Provider>
      </TurnAgentProvider>
    )
    return { open, onNavigate }
  }

  it("says what the op is, not that a sub-agent is starting", () => {
    renderGroups("trae")
    expect(screen.getByText(`${m.collabAgent.opWait} #019a1cf0`)).toBeVisible()
    expect(screen.queryByText(m.contentParts.agentFallbackTitle)).toBeNull()
    // TRAE CLI's child thread is no session codeg can read: nothing to open.
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("opens a codex child's session from its row", async () => {
    const { open, onNavigate } = renderGroups("codex")
    await userEvent.click(
      screen.getByRole("button", { name: `${m.collabAgent.opWait} #019a1cf0` })
    )
    expect(onNavigate).toHaveBeenCalledOnce()
    expect(open).toHaveBeenCalledWith(
      expect.objectContaining({
        kind: "agentSession",
        sessionId: CHILD,
        agentType: "codex",
        live: true,
      })
    )
  })
})
