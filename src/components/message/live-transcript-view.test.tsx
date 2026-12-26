import { render, screen } from "@testing-library/react"
import { expect, it, vi } from "vitest"

import {
  OwnConnectionProvider,
  useOwnConnection,
} from "@/components/message/own-connection-context"

import { LiveTranscriptView } from "./live-transcript-view"

const h = vi.hoisted(() => ({ stopped: false }))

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
    getConnection: () => undefined,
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
  MessageListView: function Transcript({ stopped }: { stopped?: boolean }) {
    const own = useOwnConnection()
    return (
      <p>
        {stopped ? "holds its turn, " : ""}acts on{" "}
        {own ? own.contextKey : "nothing"}
      </p>
    )
  },
}))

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
