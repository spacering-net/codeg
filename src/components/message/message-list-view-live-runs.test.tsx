/**
 * The live activity row above the composer: the running turn's figures, and
 * the "N running" chip for work that outlives the turn — so the row stays
 * after the turn ends while any of that work still runs. And the account a
 * sub-agent's session is read on, as the thread tells its parts.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list stubbed out.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { Item } from "@/lib/agent-contract"
import type { CollabTree } from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import type { AsyncTaskRecord } from "@/lib/types"
import { resetConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  completeTurnEvents,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"
import type { TurnAgent } from "./turn-agent-context"

const collab = vi.hoisted(() => ({ tree: null as CollabTree | null }))
vi.mock("@/hooks/use-collab-tree", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-collab-tree")>()),
  useCollabSelect: <T,>(
    _conversationId: number | null,
    select: (tree: CollabTree | null) => T
  ): T => select(collab.tree),
}))
const { rendered } = vi.hoisted(() => ({
  rendered: {
    rows: [] as { key: string; item: ThreadRenderItem }[],
    thread: null as TurnAgent | null,
  },
}))

// No assistants' roster read here: whether a reply can be checked (10.3)
// is not what this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    getItemKey,
  }: {
    items: ThreadRenderItem[]
    getItemKey: (item: ThreadRenderItem, index: number) => string
  }) => {
    rendered.rows = items.map((item, index) => ({
      key: getItemKey(item, index),
      item,
    }))
    return null
  },
}))
vi.mock("@/components/ai-elements/message-thread", () => ({
  MessageThread: ({ children }: { children: ReactNode }) => (
    <div>{children}</div>
  ),
  MessageThreadScrollButton: () => null,
}))
vi.mock("use-stick-to-bottom", () => ({
  useStickToBottomContext: () => ({ scrollToBottom: () => {} }),
}))
vi.mock("@/components/chat/agent-plan-overlay", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/chat/agent-plan-overlay")
  >()),
  AgentPlanOverlay: () => null,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => null,
}))
vi.mock("@/components/message/session-viewer-host", async () => {
  const { useEffect } = await import("react")
  const { useTurnAgent } = await import("./turn-agent-context")
  function SessionViewerHost({ children }: { children: ReactNode }) {
    const thread = useTurnAgent()
    useEffect(() => {
      rendered.thread = thread
    })
    return <>{children}</>
  }
  return { SessionViewerHost }
})
vi.mock("@/components/message/selection-action-bubble", () => ({
  SelectionActionBubble: () => null,
}))
vi.mock("@/components/message/use-transcript-known-invocations", () => ({
  useTranscriptKnownInvocations: () => null,
}))
vi.mock("@/hooks/use-model-labels", () => ({
  useModelLabels: () => (id: string | null | undefined) => id ?? null,
}))
vi.mock("@/hooks/use-appearance", () => ({
  useChatAnimationsEnabled: () => false,
}))
vi.mock("@/contexts/workspace-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/workspace-context")>()),
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))

import { MessageListView, type LiveRunsSource } from "./message-list-view"

const CID = 41
const TURN = "turn-1"
const at = (n: number) => new Date(1_700_000_000_000 + n * 1000).toISOString()

const REPLY = replyItem("a1", TURN, "Running them now. All 48 pass.")

/**
 * The conversation with its one prompt. `reply` makes its turn the running
 * one, with that much of the reply in; without, the turn has ended. `empty`
 * leaves the history unloaded.
 */
function seed(opts: { empty?: boolean; reply?: Item[] } = {}): void {
  const user = { ...userItem("u1", TURN, "Run the tests"), at: at(1) }
  seedRuntimeSessions(
    runtimeSession(CID, {
      externalId: "ext-41",
      transcript: opts.empty
        ? null
        : opts.reply
          ? fixtureTranscript(
              [{ turn_id: TURN, attempt: 1 }],
              [user, ...opts.reply.map((item) => ({ ...item, at: at(2) }))]
            )
          : fixtureTranscript(
              [{ turn_id: TURN, attempt: 1, stop_reason: "end_turn" }],
              [user]
            ),
    })
  )
}

const NO_RUNS: LiveRunsSource = {
  asyncTasks: [],
  backgroundTasks: [],
}

const SHELL: AsyncTaskRecord = {
  task_id: "bg-1",
  name: "pnpm dev",
  task_type: "shell",
  description: "",
  show_in_transcript: false,
  can_stop: true,
  state: "running",
}

function view(props: {
  connStatus: "prompting" | "connected"
  liveRuns: LiveRunsSource
  detailLoading?: boolean
  detailError?: string | null
}) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus={props.connStatus}
        liveRuns={props.liveRuns}
        detailLoading={props.detailLoading}
        detailError={props.detailError}
      />
    </NextIntlClientProvider>
  )
}

const timer = () => document.querySelector("svg.lucide-timer")
const chip = (count: number) =>
  screen.queryByRole("button", { name: `${count} running` })

beforeEach(() => {
  resetConversationRuntimeStore()
  rendered.rows = []
  rendered.thread = null
  collab.tree = null
})

afterEach(() => {
  cleanup()
  resetConversationRuntimeStore()
  vi.restoreAllMocks()
})

describe("MessageListView: the live activity row", () => {
  it("shows the running turn's figures, with no chip while nothing else runs", () => {
    seed({ reply: [REPLY] })
    render(view({ connStatus: "prompting", liveRuns: NO_RUNS }))
    expect(timer()).not.toBeNull()
    expect(screen.queryByRole("button", { name: /running/ })).toBeNull()
  })

  it("stays after the turn ends while work it left still runs, the chip alone on it", () => {
    seed({ reply: [REPLY] })
    const running = { ...NO_RUNS, asyncTasks: [SHELL] }
    const { rerender } = render(
      view({ connStatus: "prompting", liveRuns: running })
    )
    expect(timer()).not.toBeNull()
    expect(chip(1)).not.toBeNull()

    act(() => {
      applyFixtureEvents(CID, ...completeTurnEvents(TURN, "a1"))
    })
    rerender(view({ connStatus: "connected", liveRuns: running }))
    expect(chip(1)).not.toBeNull()
    expect(timer()).toBeNull()

    // The work ends too: the row goes (at once, with animations off).
    rerender(
      view({
        connStatus: "connected",
        liveRuns: {
          ...NO_RUNS,
          asyncTasks: [{ ...SHELL, state: "completed" }],
        },
      })
    )
    expect(chip(1)).toBeNull()
  })

  it("goes in the render its turn ends in, though a slide shut could play", () => {
    // A slide shut waits on the main thread (animationend, or its fallback
    // timer); anything stalling that thread as a turn ends left the figures
    // up over an idle composer. jsdom plays no animations, so say one would.
    const computed = window.getComputedStyle
    vi.spyOn(window, "getComputedStyle").mockImplementation(
      (element, pseudo) =>
        element.classList.contains("slide-slot")
          ? ({
              animationName: "slide-slot-close",
              animationDuration: "0.18s",
            } as CSSStyleDeclaration)
          : computed(element, pseudo)
    )
    seed({ reply: [REPLY] })
    const { rerender } = render(
      view({ connStatus: "prompting", liveRuns: NO_RUNS })
    )
    expect(timer()).not.toBeNull()

    // The status flips first; the turn's own end arrives after, so the
    // transcript still holds it running here.
    rerender(view({ connStatus: "connected", liveRuns: NO_RUNS }))
    expect(timer()).toBeNull()
    expect(document.querySelector(".slide-slot")).toBeNull()
  })

  it("comes up for work running past any turn — an agent it started, say — with no turn at all", () => {
    collab.tree = collabTreeFixture([
      collabAgentFixture({ parent_id: CID }),
      // Another agent's, and one that is done.
      collabAgentFixture({ conversation_id: 8, parent_id: 7 }),
      collabAgentFixture({
        conversation_id: 9,
        parent_id: CID,
        status: "completed",
      }),
    ])
    seed()
    render(view({ connStatus: "connected", liveRuns: NO_RUNS }))
    expect(chip(1)).not.toBeNull()
    expect(timer()).toBeNull()
  })

  // What runs is the connection's, not the transcript's: a conversation whose
  // history is still loading — or failed to — still lists it, and can stop it.
  it.each([
    ["loading", { detailLoading: true }],
    ["failed to load", { detailError: "Could not read the transcript" }],
  ])(
    "lists the work, with its stop, while the history has %s",
    async (_, state) => {
      seed({ empty: true })
      const onStopAsyncTask = vi.fn().mockResolvedValue(true)
      render(
        view({
          connStatus: "connected",
          liveRuns: { ...NO_RUNS, asyncTasks: [SHELL], onStopAsyncTask },
          ...state,
        })
      )
      await userEvent.click(chip(1)!)
      await userEvent.click(
        await screen.findByRole("button", {
          name: enMessages.Folder.chat.asyncTasks.stop,
        })
      )
      expect(onStopAsyncTask).toHaveBeenCalledWith("bg-1")
    }
  )

  it("reads a background sub-agent's row off its launch card, however the agent names the call", async () => {
    const call = "seg:grok:s:tool:call-1"
    const base = { turn_id: TURN, status: "in_progress" as const }
    seed({
      reply: [
        {
          ...base,
          id: call,
          // A background launch settles at once.
          status: "completed",
          type: "tool_call",
          name: "spawn_subagent",
          canonical: "subagent",
          input: { subagent_type: "explore", description: "map repo" },
          output: "Subagent started in background.\nsubagent_id: sub-1",
          subagent_ref: `${call}:subagent`,
        },
        {
          ...base,
          id: `${call}:subagent`,
          type: "subagent",
          agent: "explore",
          child_session_id: "sub-1",
          progress: { tool_calls: 6, turns: 2 },
        },
        {
          ...base,
          id: "seg:grok:s:task:sub-1",
          parent_id: call,
          type: "background_task",
          task_id: "sub-1",
          kind: "other",
          name: "map repo",
          tool_call: call,
        },
      ],
    })
    act(() => applyFixtureEvents(CID, ...completeTurnEvents(TURN)))
    render(
      view({
        connStatus: "connected",
        liveRuns: {
          ...NO_RUNS,
          backgroundTasks: [
            {
              task_id: "sub-1",
              kind: "agent",
              tool_use_id: "call-1",
              description: "map repo",
              started_at_ms: 1_000,
            },
          ],
        },
      })
    )
    await userEvent.click(chip(1)!)
    expect(await screen.findByText("explore: map repo")).toBeVisible()
    expect(screen.getByText(/6 tool calls · 2 turns/)).toBeVisible()
  })

  it("counts the streaming reply's sub-agents still at work", () => {
    seed({
      reply: [
        {
          id: "agent-1",
          turn_id: TURN,
          status: "in_progress",
          type: "tool_call",
          name: "Agent",
          canonical: "subagent",
          title: "Agent",
          kind: "other",
          input: {
            subagent_type: "Explore",
            description: "Find the flaky test",
            prompt: "…",
          },
        },
      ],
    })
    render(view({ connStatus: "prompting", liveRuns: NO_RUNS }))
    expect(timer()).not.toBeNull()
    expect(chip(1)).not.toBeNull()
  })
})

describe("MessageListView: a sub-agent's account", () => {
  it("is the one its part of the conversation ran on", () => {
    const launch = (id: string, turnId: string): Item => ({
      id,
      turn_id: turnId,
      status: "completed",
      type: "tool_call",
      name: "Agent",
      canonical: "subagent",
    })
    const transcript = fixtureTranscript(
      [
        { turn_id: "t1", attempt: 1, stop_reason: "end_turn" },
        { turn_id: "t2", attempt: 1, stop_reason: "end_turn" },
      ],
      [
        userItem("u1", "t1", "Look around"),
        launch("agent-1", "t1"),
        {
          id: "s0:move:1",
          status: "completed",
          type: "segment_boundary",
          from_instance: "claude_code@work",
          to_instance: "claude_code@home",
          method: "fresh_with_handoff",
          reason: "manual",
        },
        userItem("u2", "t2", "And again"),
        launch("agent-2", "t2"),
      ]
    )
    transcript.session = { instance: "claude_code@home" }
    seedRuntimeSessions(runtimeSession(CID, { transcript }))
    render(view({ connStatus: "connected", liveRuns: NO_RUNS }))
    expect(rendered.thread?.accountOf?.("agent-1")).toBe("claude_code@work")
    expect(rendered.thread?.accountOf?.("agent-2")).toBe("claude_code@home")
  })
})
