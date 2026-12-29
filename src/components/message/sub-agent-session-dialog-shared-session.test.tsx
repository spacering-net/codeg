/**
 * The sub-agent drawer shares the child conversation's runtime session with
 * every other view of it (the parent's delegation row, the assistant page).
 * Opening and closing the drawer binds and releases the drawer's own view of
 * the child's transcript — never the session, whose open requests the other
 * views still show and answer.
 *
 * Renders the real drawer against the real runtime store; the connection
 * store and the message list are stubbed.
 */
import { cleanup, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AgentRequest } from "@/lib/agent-contract"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { selectOpenRequests } from "@/stores/conversation-runtime/selectors"
import {
  FIXTURE_CONNECTION,
  fixtureTranscript,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"

const mockUnbind = vi.fn()
const mockBindTranscriptView = vi.fn(() => mockUnbind)
const mockRefetchDetail = vi.fn()

vi.mock("@/stores/conversation-runtime-store", async () => {
  const actual = await vi.importActual<
    typeof import("@/stores/conversation-runtime-store")
  >("@/stores/conversation-runtime-store")
  // The store's own actions, but no history read: nothing here is fetched.
  let actions: ReturnType<typeof actual.useConversationRuntimeActions> | null =
    null
  return {
    ...actual,
    useConversationRuntimeActions: () =>
      (actions ??= {
        ...actual.useConversationRuntimeStore.getState().actions,
        refetchDetail: mockRefetchDetail,
      }),
  }
})

vi.mock("@/contexts/acp-connections-context", async () => {
  const actual = await vi.importActual<
    typeof import("@/contexts/acp-connections-context")
  >("@/contexts/acp-connections-context")
  return {
    ...actual,
    useConnectionStore: () => ({
      subscribeKey: () => () => {},
      getConnection: () => undefined,
      getConnectPending: () => undefined,
      getConnectError: () => undefined,
      getActiveKey: () => null,
      subscribeActiveKey: () => () => {},
    }),
    useAcpActions: () => mockAcpActions,
  }
})

const mockAcpActions = {
  bindTranscriptView: mockBindTranscriptView,
}

vi.mock("@/hooks/use-conversation-detail", () => ({
  useConversationDetail: () => ({
    detail: null,
    loading: false,
    error: null,
    acpLoadError: null,
  }),
}))

vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: () => <div data-testid="message-list-view" />,
}))

import { SubAgentSessionDialog } from "./sub-agent-session-dialog"

const CHILD = 99
const TURN = "turn-1"

/** A sign-in link the child's MCP server is waiting on. */
const REQUEST: AgentRequest = {
  request_id: "req-1",
  turn_id: TURN,
  response_route: "live",
  type: "url",
  server: "kimi",
  message: "Sign in to continue",
  url: "https://example.com/oauth",
}

function seedChild(): void {
  seedRuntimeSessions(
    runtimeSession(CHILD, {
      transcript: fixtureTranscript(
        [{ turn_id: TURN, attempt: 1 }],
        [userItem("u1", TURN, "check the failing tests")],
        [REQUEST]
      ),
    })
  )
}

function drawer(open: boolean) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SubAgentSessionDialog
        open={open}
        onOpenChange={() => {}}
        childConversationId={CHILD}
        childConnectionId={FIXTURE_CONNECTION}
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    </NextIntlClientProvider>
  )
}

const openRequests = () =>
  selectOpenRequests(useConversationRuntimeStore.getState(), CHILD)

beforeEach(() => {
  resetConversationRuntimeStore()
  mockUnbind.mockReset()
  mockBindTranscriptView.mockClear()
  mockRefetchDetail.mockReset()
})

afterEach(() => {
  cleanup()
  resetConversationRuntimeStore()
})

describe("SubAgentSessionDialog: a shared child session", () => {
  it("leaves the session and its outstanding request to the other views when it closes", () => {
    seedChild()
    const { rerender } = render(drawer(true))
    expect(screen.getByTestId("message-list-view")).toBeInTheDocument()
    expect(mockBindTranscriptView).toHaveBeenCalledWith(
      FIXTURE_CONNECTION,
      CHILD
    )

    rerender(drawer(false))
    expect(mockUnbind).toHaveBeenCalledTimes(1)
    // Still there for the parent's row to show and answer.
    expect(
      useConversationRuntimeStore.getState().byConversationId.has(CHILD)
    ).toBe(true)
    expect(openRequests()).toEqual([REQUEST])

    // Opening it again binds afresh and finds the request where it was.
    rerender(drawer(true))
    expect(mockBindTranscriptView).toHaveBeenCalledTimes(2)
    expect(openRequests()).toEqual([REQUEST])
  })
})
