/**
 * A reply that finishes streaming settles into history in the same row: the
 * virtual list keeps its key, so React keeps the reply's DOM instead of
 * tearing it down and drawing it again at the moment it finishes. What it
 * cost comes a moment later, from the agent's own records.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list stubbed to record the keys it is handed.
 */
import { act, cleanup, render } from "@testing-library/react"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { resetConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  completeTurnEvents,
  FIXTURE_CONNECTION,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"

const { stableT, getReplyStats, rendered } = vi.hoisted(() => ({
  stableT: (key: string) => key,
  getReplyStats: vi.fn(),
  rendered: {
    rows: [] as { key: string; item: ThreadRenderItem }[],
  },
}))

vi.mock("next-intl", () => ({
  useTranslations: () => stableT,
  useLocale: () => "en",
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
vi.mock("@/lib/api/reply-stats", () => ({ getReplyStats }))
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

const CID = 41
const TURN = "turn-1"

function seed(): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      externalId: "ext-41",
      transcript: fixtureTranscript(
        [{ turn_id: TURN, attempt: 1 }],
        [
          userItem("u1", TURN, "Run the tests"),
          replyItem("a1", TURN, "Running them now. All 48 pass."),
        ]
      ),
    })
  )
}

const reply = () => {
  const row = rendered.rows.find(
    (r) => r.item.kind === "turn" && r.item.group.role === "assistant"
  )
  if (!row || row.item.kind !== "turn") throw new Error("no reply row")
  return { key: row.key, phase: row.item.phase, group: row.item.group }
}

beforeEach(() => {
  resetConversationRuntimeStore()
  getReplyStats.mockReset().mockResolvedValue([])
  rendered.rows = []
})

afterEach(() => {
  cleanup()
  resetConversationRuntimeStore()
})

describe("MessageListView: a reply settling into history", () => {
  it("keeps its row's key, so the reply is not drawn again", () => {
    seed()
    render(
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="prompting"
      />
    )
    const live = reply()
    expect(live.phase).toBe("streaming")

    act(() => {
      applyFixtureEvents(CID, ...completeTurnEvents(TURN, "a1"))
    })
    const settled = reply()
    expect(settled.phase).toBe("persisted")
    expect(settled.key).toBe(live.key)
  })

  it("gets its token counts and model once it has ended", async () => {
    vi.useFakeTimers()
    try {
      const usage = {
        input_tokens: 12,
        output_tokens: 34,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
      }
      getReplyStats.mockResolvedValue([
        { item_id: "a1", usage, models: ["claude-opus-5-5"] },
      ])
      seed()
      render(
        <MessageListView
          conversationId={CID}
          imageRoot={null}
          agentType="claude_code"
          availableCommands={[]}
          connStatus="prompting"
        />
      )
      expect(getReplyStats).not.toHaveBeenCalled()

      act(() => {
        applyFixtureEvents(CID, ...completeTurnEvents(TURN, "a1"))
      })
      const { key } = reply()
      await act(() => vi.advanceTimersByTimeAsync(1000))
      expect(getReplyStats).toHaveBeenCalledWith(CID, FIXTURE_CONNECTION)
      expect(reply().group.usage).toEqual(usage)
      expect(reply().group.model).toBe("claude-opus-5-5")
      expect(reply().key).toBe(key)
    } finally {
      vi.useRealTimers()
    }
  })
})
