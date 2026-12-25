import { render, screen } from "@testing-library/react"
import { expect, it, vi } from "vitest"

import {
  OwnConnectionProvider,
  useOwnConnection,
} from "@/components/message/own-connection-context"

import { LiveTranscriptView } from "./live-transcript-view"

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
  MessageListView: function Transcript() {
    const own = useOwnConnection()
    return <p>acts on {own ? own.contextKey : "nothing"}</p>
  },
}))

/** A sub-agent's transcript opens inside its parent's conversation: "Don't
 *  wait" in it once stopped the parent. */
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
