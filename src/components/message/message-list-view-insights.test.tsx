/**
 * The conversation page's transcript hands its message navigator, plan and
 * sub-agents to the Session Details side panel (`insightsInSidebar`); every
 * other transcript keeps the plan and sub-agent chips over its messages.
 *
 * Renders the real `MessageListView` against a seeded runtime store. Only the
 * pieces that need a real layout engine (the virtual list, the stick-to-bottom
 * thread) and the overlays themselves are stubbed — the list stub exposes the
 * scroll handle so a navigator jump is observable.
 */
import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import type { ReactNode, RefObject } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  ContentBlock,
  DbConversationDetail,
  MessageTurn,
} from "@/lib/types"
import type { TranscriptPage } from "@/lib/agent-contract"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { itemsOfLegacyTurn } from "@/lib/adapters/__fixtures__/legacy-turn"
import {
  FIXTURE_CONNECTION,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import {
  demandTranscriptNav,
  useTranscriptInsightsStore,
  type TranscriptInsights,
} from "@/stores/transcript-insights-store"
import type { MessageScrollContextValue } from "./message-scroll-context"

const { api, stableT, scrollToIndex, viewport } = vi.hoisted(() => ({
  api: { getTranscriptOutline: vi.fn(), getTranscriptPage: vi.fn() },
  stableT: (key: string) => key,
  scrollToIndex: vi.fn(),
  // What the list was last told to report its top row to.
  viewport: {
    listener: undefined as
      | undefined
      | ((top: { index: number; atEnd: boolean }) => void),
  },
}))

vi.mock("next-intl", () => ({ useTranslations: () => stableT }))
// No assistants' roster read here: whether a reply can be checked (10.3)
// is not what this file is about.
vi.mock("@/stores/personal-agent-roster-store", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/personal-agent-roster-store")
  >()),
  useRoster: () => null,
}))
vi.mock("@/lib/api", () => ({
  getFolderConversation: vi.fn(),
  // The transcript's image scope holds them even without a folder.
  readFileBase64: vi.fn(),
  readWorkspaceFileBase64: vi.fn(),
}))
vi.mock("@/lib/api/transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/transcript")>()),
  getTranscriptOutline: api.getTranscriptOutline,
  getTranscriptPage: api.getTranscriptPage,
}))
vi.mock("@/components/message/virtualized-message-thread", () => ({
  VirtualizedMessageThread: ({
    scrollApiRef,
    onViewportTopChange,
  }: {
    scrollApiRef: RefObject<MessageScrollContextValue | null>
    onViewportTopChange?: (top: { index: number; atEnd: boolean }) => void
  }) => {
    scrollApiRef.current = {
      scrollToIndex,
    } as unknown as MessageScrollContextValue
    viewport.listener = onViewportTopChange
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
  AgentPlanOverlay: () => <div data-testid="plan-overlay" />,
}))
vi.mock("@/components/chat/sub-agent-overlay", () => ({
  SubAgentOverlay: () => <div data-testid="sub-agent-overlay" />,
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
vi.mock("@/lib/browser/use-page-handoff-name", () => ({
  usePageHandoffName: () => "page",
}))

import { MessageListView } from "./message-list-view"

const CID = 31
const at = (n: number) => new Date(1_700_000_000_000 + n * 1000).toISOString()

function turn(
  id: string,
  role: MessageTurn["role"],
  blocks: ContentBlock[],
  n: number
): MessageTurn {
  return { id, role, blocks, timestamp: at(n) }
}

function delegateCall(id: string, taskId: string): ContentBlock[] {
  return [
    {
      type: "tool_use",
      tool_use_id: id,
      tool_name: "mcp__codeg-mcp__delegate_to_agent",
      input_preview: JSON.stringify({ agent_type: "codex", task: "dig" }),
    },
    {
      type: "tool_result",
      tool_use_id: id,
      output_preview: JSON.stringify({ task_id: taskId, status: "running" }),
      is_error: false,
    },
  ]
}

const TURNS: MessageTurn[] = [
  turn("u1", "user", [{ type: "text", text: "first message" }], 1),
  turn("a1", "assistant", delegateCall("tu-1", "task-1"), 2),
  turn("u2", "user", [{ type: "text", text: "second message" }], 3),
  turn(
    "a2",
    "assistant",
    [
      {
        type: "tool_use",
        tool_use_id: "todo-1",
        tool_name: "TodoWrite",
        input_preview: JSON.stringify({
          todos: [
            { content: "Read the code", status: "completed" },
            { content: "Write the fix", status: "in_progress" },
          ],
        }),
      },
      ...delegateCall("tu-2", "task-2"),
    ],
    4
  ),
]

function detail(): DbConversationDetail {
  return {
    summary: {
      id: CID,
      folder_id: 1,
      agent_type: "claude_code",
      title: "t",
      title_locked: false,
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: "ext-1",
      message_count: TURNS.length,
      child_count: 0,
      created_at: at(0),
      updated_at: at(9),
      pinned_at: null,
    },
    turns: TURNS,
    session_stats: null,
  }
}

/** Each round (a user message and its reply) is a finished turn. */
const ROUNDS = [
  { turnId: "t1", turns: TURNS.slice(0, 2) },
  { turnId: "t2", turns: TURNS.slice(2) },
]

function seed(): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      externalId: "ext-1",
      detail: detail(),
      transcript: fixtureTranscript(
        ROUNDS.map(({ turnId }) => ({
          turn_id: turnId,
          attempt: 1,
          stop_reason: "end_turn" as const,
        })),
        ROUNDS.flatMap(({ turnId, turns }) =>
          turns.flatMap((turn) => itemsOfLegacyTurn(turn, { turnId }))
        )
      ),
    })
  )
}

function renderTranscript(insightsInSidebar: boolean) {
  return render(
    <MessageListView
      conversationId={CID}
      imageRoot={null}
      agentType="claude_code"
      availableCommands={[]}
      connStatus="connected"
      insightsInSidebar={insightsInSidebar}
    />
  )
}

function published(): TranscriptInsights | undefined {
  return useTranscriptInsightsStore.getState().byConversationId.get(CID)
    ?.insights
}

beforeEach(() => {
  resetConversationRuntimeStore()
  scrollToIndex.mockClear()
  api.getTranscriptOutline.mockReset()
  api.getTranscriptPage.mockReset()
  viewport.listener = undefined
})

afterEach(() => {
  cleanup()
  useTranscriptInsightsStore.setState({
    byConversationId: new Map(),
    navDemand: new Map(),
  })
})

describe("MessageListView insights", () => {
  it("keeps the plan and sub-agent chips on a transcript without a side panel", () => {
    seed()
    renderTranscript(false)
    expect(screen.getByTestId("plan-overlay")).toBeInTheDocument()
    expect(screen.getByTestId("sub-agent-overlay")).toBeInTheDocument()
    expect(published()).toBeUndefined()
  })

  it("hands the plan and the message count to the side panel instead", () => {
    seed()
    renderTranscript(true)
    expect(screen.queryByTestId("plan-overlay")).not.toBeInTheDocument()
    expect(screen.queryByTestId("sub-agent-overlay")).not.toBeInTheDocument()

    const insights = published()
    expect(insights?.nav.count).toBe(2)
    // Rows are only built once the panel asks for them.
    expect(insights?.nav.entries).toEqual([])
    expect(insights?.plan.entries.map((entry) => entry.content)).toEqual([
      "Read the code",
      "Write the fix",
    ])
    expect(insights?.plan.streaming).toBe(false)
  })

  it("builds the navigator rows on demand, and jumps through its own list", () => {
    seed()
    renderTranscript(true)
    act(() => {
      demandTranscriptNav(CID)
    })
    const entries = published()?.nav.entries ?? []
    expect(entries.map((entry) => entry.label)).toEqual([
      "first message",
      "second message",
    ])
    // Each message lists the sub-agents its round started.
    expect(
      entries.map((entry) =>
        entry.subAgents.map((source) => source.parentToolUseId)
      )
    ).toEqual([["tu-1"], ["tu-2"]])
    const second = entries[1]
    expect(second.threadIndex).not.toBeNull()
    act(() => published()?.actions.selectNavEntry(second))
    expect(scrollToIndex).toHaveBeenCalledWith(second.threadIndex, {
      align: "start",
      smooth: false,
    })
  })

  it("tells the navigator nothing runs while the agent is idle", () => {
    seed()
    renderTranscript(true)
    expect(published()?.nav.running).toBeNull()
  })

  it("tells the navigator which message the agent is answering", () => {
    seed()
    render(
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="prompting"
        insightsInSidebar
      />
    )
    expect(published()?.nav.running).toEqual({ turnId: "u2" })
  })

  /** The seeded rounds under two older ones: the window's cursor. */
  function seedWindow(): void {
    seed()
    useConversationRuntimeStore.setState((state) => {
      const session = state.byConversationId.get(CID)!
      const older = { before: 2, prefix_hash: "h2", user_messages: 2 }
      const transcript = { ...session.transcript!, older }
      return {
        byConversationId: new Map([[CID, { ...session, transcript }]]),
      }
    })
  }
  const olderPage = (): TranscriptPage => ({
    seq: 1,
    turns: ["t-2", "t-1"].map((turn_id) => ({
      turn_id,
      attempt: 1,
      stop_reason: "end_turn" as const,
    })),
    items: [
      userItem("u-2", "t-2", "the oldest"),
      userItem("u-1", "t-1", "an older one"),
    ],
  })

  it("counts the messages above a loaded window, unread until wanted", () => {
    seedWindow()
    renderTranscript(true)
    expect(published()?.nav.count).toBe(4)
    expect(published()?.nav.earlier).toBeNull()
    expect(api.getTranscriptOutline).not.toHaveBeenCalled()
  })

  it("lists the messages above the window, and pages one in to jump to it", async () => {
    const landing: { land?: (outline: TranscriptPage) => void } = {}
    api.getTranscriptOutline.mockReturnValue(
      new Promise<TranscriptPage>((resolve) => {
        landing.land = resolve
      })
    )
    seedWindow()
    renderTranscript(true)
    act(() => {
      demandTranscriptNav(CID)
    })
    const cursor = { before: 2, prefix_hash: "h2", user_messages: 2 }
    expect(api.getTranscriptOutline).toHaveBeenCalledWith(
      FIXTURE_CONNECTION,
      cursor
    )
    // The loaded messages have their numbers before the rest is listed.
    expect(published()?.nav.earlier).toBe("loading")
    expect(published()?.nav.entries.map((entry) => entry.ordinal)).toEqual([
      3, 4,
    ])

    await act(async () => landing.land?.(olderPage()))
    await waitFor(() => expect(published()?.nav.earlier).toBeNull())
    const entries = published()?.nav.entries ?? []
    expect(
      entries.map((entry) => [entry.ordinal, entry.turnId, entry.turnIndex])
    ).toEqual([
      [1, "u-2", 0],
      [2, "u-1", 1],
      [3, "u1", null],
      [4, "u2", null],
    ])

    const whole = olderPage()
    whole.items!.push(replyItem("a-1", "t-1", "done", "completed"))
    api.getTranscriptPage.mockResolvedValue(whole)
    await act(async () => published()?.actions.selectNavEntry(entries[1]))
    expect(api.getTranscriptPage).toHaveBeenCalledTimes(1)
    await waitFor(() =>
      expect(scrollToIndex).toHaveBeenCalledWith(1, {
        align: "start",
        smooth: false,
      })
    )
    // Everything is loaded now: the same messages, all in the thread.
    const nav = published()?.nav
    expect(nav?.count).toBe(4)
    expect(nav?.entries.map((entry) => entry.threadIndex)).toEqual([0, 1, 3, 5])
    expect(api.getTranscriptOutline).toHaveBeenCalledTimes(1)
  })

  it("follows the message the transcript shows while the rows are wanted", () => {
    seed()
    renderTranscript(true)
    // Nobody shows the rows: the list isn't asked where it is.
    expect(viewport.listener).toBeUndefined()
    expect(published()?.nav.currentTurnId).toBeNull()

    let release = () => {}
    act(() => {
      release = demandTranscriptNav(CID)
    })
    // Thread: u1, its reply, u2, its reply.
    act(() => viewport.listener?.({ index: 1, atEnd: false }))
    expect(published()?.nav.currentTurnId).toBe("u1")
    act(() => viewport.listener?.({ index: 2, atEnd: false }))
    expect(published()?.nav.currentTurnId).toBe("u2")
    act(() => viewport.listener?.({ index: 0, atEnd: true }))
    expect(published()?.nav.currentTurnId).toBe("u2")

    act(() => release())
    expect(viewport.listener).toBeUndefined()
    expect(published()?.nav.currentTurnId).toBeNull()
  })

  it("takes its insights back when it unmounts", () => {
    seed()
    const { unmount } = renderTranscript(true)
    expect(published()).toBeDefined()
    unmount()
    expect(published()).toBeUndefined()
  })
})
