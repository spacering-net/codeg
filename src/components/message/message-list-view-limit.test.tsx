/**
 * What a usage limit adds to the transcript: the card under the failed last
 * turn, only where a person drives the conversation, and the line over the
 * composer while the conversation moves or waits.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list replaced by a plain one.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { resetAgentInstancesForTest } from "@/components/agents/instance-picker/use-agent-instances"
import {
  account,
  failureFixture,
} from "@/components/chat/__fixtures__/agent-contract"
import { resetLimitCards } from "@/components/chat/limit-card"
import enMessages from "@/i18n/messages/en.json"
import type { SessionView, TurnSummary } from "@/lib/agent-contract"
import type { ConversationKind, DbConversationDetail } from "@/lib/types"
import { resetConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"
import type { ThreadRenderItem } from "./message-list-view"

const accounts = vi.hoisted(() => ({ list: [] as unknown[] }))

vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: async () => accounts.list,
}))
vi.mock("@/lib/api/conversation-move", () => ({
  getConversationMoveFacts: async () => ({
    facts: {},
    plan: { type: "transplant" },
  }),
  setConversationStayOnAccount: vi.fn(),
  switchConversationInstance: vi.fn(),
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
const LIMIT = failureFixture("usage_limit")
const FAILED: TurnSummary = {
  turn_id: "t1",
  attempt: 1,
  stop_reason: "error",
  failure: LIMIT,
}

function seed({
  turn = FAILED,
  session = { instance: "claude_code@work" },
  kind,
}: {
  turn?: TurnSummary
  session?: SessionView
  kind?: ConversationKind
} = {}): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      detail: kind
        ? ({ summary: { id: CID, folder_id: 1, kind } } as DbConversationDetail)
        : null,
      transcript: {
        ...fixtureTranscript(
          [turn],
          [
            userItem("u1", "t1", "Hello"),
            replyItem("a1", "t1", "Working on it.", "completed"),
          ]
        ),
        session,
      },
    })
  )
}

async function show(offerLimitSwitch = true) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="connected"
        offerLimitSwitch={offerLimitSwitch}
      />
    </NextIntlClientProvider>
  )
  // The accounts and what moving to them would do.
  await act(async () => {})
  await act(async () => {})
}

const card = () => screen.queryByTestId("limit-card")

beforeEach(() => {
  accounts.list = [
    account("claude_code", "Claude Code"),
    account("claude_code@work", "Work"),
  ]
  resetConversationRuntimeStore()
  resetAgentInstancesForTest()
  resetLimitCards()
})
afterEach(cleanup)

describe("MessageListView: a turn that ended on a usage limit", () => {
  it("offers to go on with another account under it", async () => {
    seed({ kind: "regular" })
    await show()
    expect(
      await screen.findByText(
        /^Work reached its weekly limit for claude-fable-1/
      )
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Switch to Claude Code and continue" })
    ).toBeInTheDocument()
  })

  it("takes the offer back once another turn starts", async () => {
    seed()
    await show()
    expect(await screen.findByTestId("limit-card")).toBeInTheDocument()
    act(() =>
      applyFixtureEvents(CID, {
        type: "turn.started",
        turn_id: "t2",
        attempt: 1,
      })
    )
    expect(card()).toBeNull()
  })

  it("offers nothing on a read-only transcript or an unattended run", async () => {
    seed()
    await show(false)
    expect(card()).toBeNull()
    cleanup()
    for (const kind of ["delegate", "loop", "personal"] as const) {
      seed({ kind })
      await show()
      expect(card()).toBeNull()
      cleanup()
    }
  })
})

describe("MessageListView: moving, and waiting for a reset", () => {
  const running: TurnSummary = { turn_id: "t1", attempt: 1 }

  it("says the turn waits for the limit to reset", async () => {
    seed({
      turn: running,
      session: {
        instance: "claude_code@work",
        retry: { next_at: LIMIT.reset_at, limit: LIMIT.limit },
      },
    })
    await show()
    expect(screen.getByTestId("relay-parked")).toHaveTextContent(
      /Waiting for the reset/
    )
    expect(card()).toBeNull()
  })

  it("says where the conversation is moving to", async () => {
    seed({
      turn: running,
      session: {
        instance: "claude_code@work",
        relay: {
          state: "moving",
          to: "claude_code",
          reason: "usage_limit_auto",
        },
      },
    })
    await show()
    expect(screen.getByTestId("relay-moving")).toHaveTextContent(
      "Moving this conversation to Claude Code…"
    )
  })
})
