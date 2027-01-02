/**
 * What the list shows while it has no messages: that they are loading, why
 * they could not be loaded, or, once a transcript says so, that there are
 * none.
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
import {
  resetConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import {
  fixtureTranscript,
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
    emptyState,
  }: {
    items: ThreadRenderItem[]
    renderItem: (item: ThreadRenderItem, index: number) => ReactNode
    emptyState: ReactNode
  }) => (
    <>
      {items.length === 0 ? emptyState : null}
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

const CID = 45
const TEXTS = enMessages.Folder.chat.messageList

/** The conversation with its row in, as opening it over a slow link leaves
 *  it. */
function seed(over: Partial<ConversationRuntimeSession>): void {
  seedRuntimeSessions(runtimeSession(CID, over))
}

function view(props: {
  detailError?: string
  onReload?: () => void
  onNewSession?: () => void
}) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="connected"
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const PROMPT: ConversationRuntimeSession["optimisticTurns"] = [
  {
    id: "msg-1",
    role: "user",
    blocks: [{ type: "text", text: "Hello" }],
    timestamp: "2026-12-27T00:00:00Z",
  },
]
const TOO_OLD = { unsupported: true, message: "Remote returned HTTP 501" }

beforeEach(() => {
  resetConversationRuntimeStore()
})
afterEach(cleanup)

describe("MessageListView: a conversation without messages yet", () => {
  it("is loading until its transcript is here, and only then empty", () => {
    seed({ transcriptLoading: true })
    render(view({}))
    expect(screen.getByText(TEXTS.loading)).toBeInTheDocument()
    expect(screen.queryByText(TEXTS.emptyConversation)).toBeNull()

    act(() => seed({ transcript: fixtureTranscript([], []) }))
    expect(screen.queryByText(TEXTS.loading)).toBeNull()
    expect(screen.getByText(TEXTS.emptyConversation)).toBeInTheDocument()
  })

  it("says why its transcript could not be loaded, with a reload", async () => {
    const onReload = vi.fn()
    seed({ transcriptError: { unsupported: false, message: "Disk error" } })
    render(view({ onReload }))
    expect(screen.getByRole("alert")).toHaveTextContent("Disk error")
    expect(screen.queryByText(TEXTS.emptyConversation)).toBeNull()
    await userEvent.click(
      screen.getByRole("button", { name: TEXTS.errorActionReload })
    )
    expect(onReload).toHaveBeenCalledTimes(1)

    // It is asked for again.
    act(() => seed({ transcriptLoading: true }))
    expect(screen.queryByRole("alert")).toBeNull()
    expect(screen.getByText(TEXTS.loading)).toBeInTheDocument()

    act(() =>
      seed({
        transcript: fixtureTranscript(
          [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
          [userItem("u1", "t1", "Hello")]
        ),
      })
    )
    expect(screen.queryByRole("alert")).toBeNull()
    expect(screen.queryByText(TEXTS.loading)).toBeNull()
  })

  it("shows the row's failure though the transcript may still come", () => {
    seed({ transcriptLoading: true })
    render(view({ detailError: "Not reachable" }))
    expect(screen.getByRole("alert")).toHaveTextContent("Not reachable")
  })

  it("keeps a message on its way in view when the history failed", () => {
    seed({
      optimisticTurns: PROMPT,
      transcriptError: { unsupported: false, message: "Disk error" },
    })
    render(view({}))
    expect(screen.queryByRole("alert")).toBeNull()
  })
})

describe("MessageListView: a remote host that is too old", () => {
  it("is what the failure says, and only a reload is offered", () => {
    seed({ transcriptError: TOO_OLD })
    render(view({ onReload: vi.fn(), onNewSession: vi.fn() }))
    expect(screen.getByRole("alert")).toHaveTextContent(TEXTS.remoteTooOld)
    expect(screen.getAllByRole("button")).toHaveLength(1)
    expect(
      screen.getByRole("button", { name: TEXTS.errorActionReload })
    ).toBeInTheDocument()
  })

  it("is said in place of a message whose reply would never show", () => {
    seed({ optimisticTurns: PROMPT, transcriptError: TOO_OLD })
    render(view({}))
    expect(screen.getByRole("alert")).toHaveTextContent(TEXTS.remoteTooOld)
  })
})
