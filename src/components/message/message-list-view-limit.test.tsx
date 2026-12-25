/**
 * What a usage limit adds to the transcript: the card under the failed last
 * turn, only where a person drives the conversation, and the line over the
 * composer while the conversation moves or waits. And the offer to go on
 * under a last turn that Codeg's closing cut off.
 *
 * Renders the real `MessageListView` against the runtime store, with the
 * virtual list replaced by a plain one.
 */
import { act, cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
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
import { noteTurnFailure } from "@/lib/usage-limits/turn-failures"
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

async function show(offerLimitSwitch = true, onContinueCutOff?: () => void) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MessageListView
        conversationId={CID}
        imageRoot={null}
        agentType="claude_code"
        availableCommands={[]}
        connStatus="connected"
        offerLimitSwitch={offerLimitSwitch}
        onContinueCutOff={onContinueCutOff}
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

  it("says the reset once, on the card, with a single account too", async () => {
    accounts.list = [account("claude_code", "Claude Code")]
    const message = "You've hit your session limit · resets 3pm"
    const failure = {
      ...LIMIT,
      message,
      reset_at: new Date(Date.now() + 3 * 3_600_000).toISOString(),
    }
    noteTurnFailure(message, true, Date.now())
    seedRuntimeSessions(
      runtimeSession(CID, {
        transcript: {
          ...fixtureTranscript(
            [{ ...FAILED, failure }],
            [
              userItem("u1", "t1", "Hello"),
              {
                id: "e1",
                turn_id: "t1",
                status: "completed",
                type: "error",
                failure,
              },
            ]
          ),
          session: { instance: "claude_code" },
        },
      })
    )
    await show()
    expect(screen.getByTestId("turn-error")).toHaveTextContent(message)
    expect(card()).toHaveTextContent(/\(resets .+\)$/)
    expect(screen.queryByTestId("limit-reset")).toBeNull()
    expect(screen.queryByRole("button", { name: /^Switch to/ })).toBeNull()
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

describe("MessageListView: a turn that Codeg's closing cut off", () => {
  const cutOff: TurnSummary = {
    turn_id: "t1",
    attempt: 1,
    stop_reason: "cancelled",
  }
  const line = () => screen.queryByTestId("cut-off-turn")

  it("offers to go on under the last turn", async () => {
    const onContinue = vi.fn()
    seed({ turn: cutOff })
    await show(true, onContinue)
    // Each thread item in its own box (the mock above): the last one.
    const box = line()?.parentElement
    expect(box?.previousElementSibling).not.toBeNull()
    expect(box?.nextElementSibling).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Continue" }))
    expect(onContinue).toHaveBeenCalledTimes(1)
  })

  it("takes the offer away while a message is on its way", async () => {
    seed({ turn: cutOff })
    await show(true, vi.fn())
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

  it("offers nothing on a read-only transcript", async () => {
    seed({ turn: cutOff })
    await show(false)
    expect(line()).toBeNull()
  })
})
