import { render, screen } from "@testing-library/react"
import { afterEach, expect, it, vi } from "vitest"

import {
  OwnConnectionProvider,
  useOwnConnection,
} from "@/components/message/own-connection-context"

import { LiveTranscriptView } from "./live-transcript-view"

const h = vi.hoisted(() => ({
  stopped: false,
  connection: undefined as { agentType: string } | undefined,
}))

vi.mock("@/stores/conversation-stops-store", () => ({
  useConversationStop: () => (h.stopped ? { conversation_id: 9 } : null),
}))
vi.mock("@/components/chat/stop-card", () => ({
  ConversationStopCard: ({ conversationId }: { conversationId: number }) =>
    h.stopped ? <p>stopped: {conversationId}</p> : null,
}))
vi.mock("@/contexts/acp-connections-context", () => {
  const store = {
    subscribeKey: () => () => {},
    getConnection: () => h.connection,
  }
  const actions = { bindTranscriptView: () => () => {} }
  return { useConnectionStore: () => store, useAcpActions: () => actions }
})
vi.mock("@/components/chat/connection-blocking-prompts", () => ({
  ConnectionBlockingPrompts: () => null,
  useOpenRequests: () => [],
}))
vi.mock("@/stores/conversation-runtime-store", () => {
  const actions = { refetchDetail: async () => {} }
  return { useConversationRuntimeActions: () => actions }
})
vi.mock("@/hooks/use-conversation-detail", () => ({
  useConversationDetail: () => ({
    loading: false,
    error: null,
    acpLoadError: null,
  }),
}))
vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: function Transcript({
    stopped,
    agentType,
  }: {
    stopped?: boolean
    agentType: string
  }) {
    const own = useOwnConnection()
    return (
      <>
        <p>
          {stopped ? "holds its turn, " : ""}acts on{" "}
          {own ? own.contextKey : "nothing"}
        </p>
        <output>{agentType}</output>
      </>
    )
  },
}))

afterEach(() => {
  h.stopped = false
  h.connection = undefined
})

/** A sub-agent's transcript opens inside its parent's conversation, whose
 *  connection what is pressed in it must not reach. */
it("acts on no connection, whatever it is shown in", () => {
  render(
    <OwnConnectionProvider value={{ contextKey: "tab-1", conversationId: 7 }}>
      <LiveTranscriptView
        conversationId={9}
        connectionId="child"
        agentType="claude_code"
      />
    </OwnConnectionProvider>
  )
  expect(screen.getByText("acts on nothing")).toBeInTheDocument()
})

it("shows why a sub-agent stopped over its transcript", () => {
  h.stopped = true
  render(
    <LiveTranscriptView
      conversationId={9}
      connectionId="child"
      agentType="claude_code"
    />
  )
  expect(screen.getByText("stopped: 9")).toBeInTheDocument()
  expect(
    screen.getByText("holds its turn, acts on nothing")
  ).toBeInTheDocument()
})

it("is of the agent its connection runs, once there is one", () => {
  const view = () => (
    <LiveTranscriptView
      conversationId={9}
      connectionId="child"
      agentType="claude_code"
    />
  )
  const { unmount } = render(view())
  expect(screen.getByRole("status")).toHaveTextContent("claude_code")
  unmount()

  // It went on with another agent than the host was told of.
  h.connection = { agentType: "codex" }
  render(view())
  expect(screen.getByRole("status")).toHaveTextContent("codex")
})
