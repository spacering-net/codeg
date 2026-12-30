/**
 * What the thread ends with while no reply streams: a turn stopped by what
 * the conversation runs on isn't shown as working while the card over the
 * composer asks about it, one that Codeg's closing cut off can be gone on
 * with, and a message the agent said nothing to yet is shown as worked on.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list replaced by a plain one.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { ContinueCutOff } from "@/components/chat/cut-off-turn"
import type { Item, ItemStatus, TurnSummary } from "@/lib/agent-contract"
import type { ConnectionStatus } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"

vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: async () => [],
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => false }))
// No assistants' roster read here: whether a reply can be checked (10.3)
// is not what this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  usageLimitsSnapshot: vi.fn(() => new Promise(() => {})),
  getFolderConversation: vi.fn(() => new Promise(() => {})),
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    items,
    renderItem,
  }: {
    items: ThreadRenderItem[]
    renderItem: (item: ThreadRenderItem, index: number) => ReactNode
  }) => (
    <>
      {items.map((item, index) => (
        <div key={index}>{renderItem(item, index)}</div>
      ))}
    </>
  ),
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
vi.mock("./live-turn-stats", () => ({
  LiveTurnStats: ({ turn }: { turn: object | null }) =>
    turn ? <div data-testid="live-turn" /> : null,
}))
vi.mock("@/components/message/session-viewer-host", () => ({
  SessionViewerHost: ({ children }: { children: ReactNode }) => <>{children}</>,
}))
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

import { MessageListView } from "./message-list-view"

const CID = 44
const CUT_OFF: TurnSummary = {
  turn_id: "t1",
  attempt: 1,
  stop_reason: "cancelled",
}
const OPEN: TurnSummary = { turn_id: "t1", attempt: 1 }

function seed(turn: TurnSummary): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      transcript: {
        ...fixtureTranscript(
          [turn],
          [
            userItem("u1", "t1", "Hello"),
            replyItem("a1", "t1", "Working on it.", "completed"),
          ]
        ),
        session: { instance: "claude_code@work" },
      },
    })
  )
}

function view({
  connStatus = "connected",
  ...props
}: {
  connStatus?: ConnectionStatus
  stopped?: boolean
  continueCutOff?: ContinueCutOff
} = {}) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus={connStatus}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const offer = (onContinue = vi.fn()): ContinueCutOff => ({
  text: "Codeg closed before this turn was finished.",
  onContinue,
})
const activity = () => screen.queryByTestId("live-turn")
const line = () => screen.queryByTestId("cut-off-turn")

beforeEach(() => {
  resetConversationRuntimeStore()
})
afterEach(cleanup)

describe("MessageListView: a turn stopped by what it runs on", () => {
  it("isn't shown as working while the card asks", () => {
    seed(OPEN)
    const { rerender } = render(view({ connStatus: "prompting" }))
    expect(activity()).not.toBeNull()
    rerender(view({ connStatus: "prompting", stopped: true }))
    expect(activity()).toBeNull()
    // It went on.
    rerender(view({ connStatus: "prompting" }))
    expect(activity()).not.toBeNull()
  })

  it("is gone on with from its card only", () => {
    seed(CUT_OFF)
    render(view({ stopped: true, continueCutOff: offer() }))
    expect(line()).toBeNull()
  })
})

describe("MessageListView: a turn that Codeg's closing cut off", () => {
  it("offers to go on under the last turn", async () => {
    const onContinue = vi.fn()
    seed(CUT_OFF)
    render(view({ continueCutOff: offer(onContinue) }))
    // Each thread item in its own box (the mock above): the last one.
    const box = line()?.parentElement
    expect(box?.previousElementSibling).not.toBeNull()
    expect(box?.nextElementSibling).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Continue" }))
    expect(onContinue).toHaveBeenCalledTimes(1)
  })

  it("takes the offer away while a message is on its way", () => {
    seed(CUT_OFF)
    render(view({ continueCutOff: offer() }))
    const { actions } = useConversationRuntimeStore.getState()
    act(() =>
      actions.appendOptimisticTurn(
        CID,
        {
          id: "msg-1",
          role: "user",
          blocks: [{ type: "text", text: "And the tests" }],
          timestamp: "2026-12-20T00:00:00Z",
        },
        "msg-1"
      )
    )
    expect(line()).toBeNull()
    // Not sent after all.
    act(() => actions.removeOptimisticTurn(CID, "msg-1"))
    expect(line()).not.toBeNull()
  })

  it("offers nothing on a read-only transcript", () => {
    seed(CUT_OFF)
    render(view())
    expect(line()).toBeNull()
  })
})

describe("MessageListView: a message nothing was said to yet", () => {
  const DONE: TurnSummary = { ...OPEN, stop_reason: "end_turn" }
  const RUNNING: TurnSummary = { turn_id: "t2", attempt: 1 }
  const EARLIER = [
    userItem("u1", "t1", "Hello"),
    replyItem("a1", "t1", "Hi.", "completed"),
  ]
  const working = () => screen.queryAllByText("Working").length

  /** The agent has taken the second message. */
  const taken = () =>
    seedRuntimeSessions(
      runtimeSession(CID, {
        transcript: fixtureTranscript(
          [DONE, RUNNING],
          [...EARLIER, userItem("u2", "t2", "And the tests")]
        ),
      })
    )

  it("shows it as worked on from the send to the reply", () => {
    seedRuntimeSessions(
      runtimeSession(CID, { transcript: fixtureTranscript([DONE], EARLIER) })
    )
    render(view({ connStatus: "prompting" }))
    expect(working()).toBe(0)
    act(() =>
      useConversationRuntimeStore.getState().actions.appendOptimisticTurn(
        CID,
        {
          id: "msg-1",
          role: "user",
          blocks: [{ type: "text", text: "And the tests" }],
          timestamp: "2026-12-20T00:00:00Z",
        },
        "msg-1"
      )
    )
    expect(working()).toBe(1)
    act(taken)
    expect(working()).toBe(1)
    const says = (item: Item) =>
      act(() => applyFixtureEvents(CID, { type: "item.upsert", item }))
    says(replyItem("a2", "t2", "Running them."))
    expect(working()).toBe(1)
    // Sent into the reply: that one goes on, no second one begins.
    says({ ...userItem("u3", "t2", "All of them"), source: "steer" } as Item)
    expect(working()).toBe(1)
  })

  it("doesn't while a card asks, nor in a conversation nobody runs", () => {
    taken()
    const { rerender } = render(
      view({ connStatus: "prompting", stopped: true })
    )
    expect(working()).toBe(0)
    rerender(view({ connStatus: "connected" }))
    expect(working()).toBe(0)
    rerender(view({ connStatus: "prompting" }))
    expect(working()).toBe(1)
  })
})

describe("MessageListView: a reply that ended without closing words", () => {
  const call = (
    id: string,
    command: string,
    status: ItemStatus = "completed"
  ): Item => ({
    id,
    turn_id: "t1",
    status,
    type: "tool_call",
    name: "Bash",
    canonical: "shell",
    title: command,
    input: { command },
    output: status === "completed" ? "ok" : undefined,
  })
  const STEPS = [
    userItem("u1", "t1", "Build it"),
    call("c1", "pnpm lint"),
    replyItem("a1", "t1", "Lint is clean.", "completed"),
  ]

  it.each<[string, TurnSummary, Item[]]>([
    [
      "a message sent into it",
      { ...OPEN, stop_reason: "end_turn" },
      [
        ...STEPS,
        call("c2", "pnpm build"),
        { ...userItem("u2", "t1", "Skip the docs"), source: "steer" } as Item,
        replyItem("a2", "t1", "Built, docs skipped.", "completed"),
      ],
    ],
    [
      "a usage limit",
      { ...OPEN, stop_reason: "error" },
      [
        ...STEPS,
        call("c2", "pnpm build"),
        {
          id: "e1",
          turn_id: "t1",
          status: "failed",
          type: "error",
          failure: { class: "usage_limit", message: "Limit reached" },
        },
      ],
    ],
    [
      "the user stopping it",
      CUT_OFF,
      [...STEPS, call("c2", "pnpm build", "cancelled")],
    ],
  ])("folds to its header: %s", async (_, turn, items) => {
    seedRuntimeSessions(
      runtimeSession(CID, { transcript: fixtureTranscript([turn], items) })
    )
    render(view())
    const fold = screen.getByRole("button", { name: "Activity" })
    expect(fold).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByText("pnpm build")).toBeNull()
    expect(screen.queryByText("Lint is clean.")).toBeNull()

    await userEvent.click(fold)
    expect(screen.getByText("Lint is clean.")).toBeInTheDocument()
    expect(screen.getByText("pnpm build")).toBeInTheDocument()
    await userEvent.click(fold)
    expect(screen.queryByText("Lint is clean.")).toBeNull()
  })

  it("is over once the turn goes on below the message sent into it", async () => {
    const headers = () =>
      [...document.querySelectorAll(".activity-capsule")].map((header) =>
        header.textContent!.startsWith("Working") ? "Working" : "Activity"
      )
    const says = (item: Item) =>
      act(() => applyFixtureEvents(CID, { type: "item.upsert", item }))
    seedRuntimeSessions(
      runtimeSession(CID, {
        transcript: fixtureTranscript(
          [OPEN],
          [...STEPS, call("c2", "pnpm build")]
        ),
      })
    )
    render(view({ connStatus: "prompting" }))
    says({ ...userItem("u2", "t1", "Skip the docs"), source: "steer" } as Item)
    // Nothing said to it yet: the reply above is what goes on.
    expect(headers()).toEqual(["Working"])

    says(call("c3", "pnpm test"))
    expect(headers()).toEqual(["Activity", "Working"])
    // One reply at work, one turning ring; the steps above stay open under
    // the reader, with a way to fold them.
    expect(document.querySelectorAll('[data-marker="working"]')).toHaveLength(1)
    expect(screen.getByText("Lint is clean.")).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Activity" }))
    expect(screen.queryByText("Lint is clean.")).toBeNull()
    expect(screen.getByText("pnpm test")).toBeInTheDocument()
  })
})
