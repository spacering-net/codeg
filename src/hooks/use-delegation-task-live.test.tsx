import { act, render, screen, waitFor } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import type { AcpEventDelivery } from "@/contexts/acp-connections-context"
import { AgentEventIntake } from "@/contexts/acp/intake"
import { DelegationProvider } from "@/contexts/delegation-context"
import { useDelegationTaskLive } from "@/hooks/use-delegation-task-live"
import type { AgentRequest, TranscriptSnapshot } from "@/lib/agent-contract"
import type { EventEnvelope } from "@/lib/types"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime/store"

/**
 * A sub-agent that is already parked on an approval when this window attaches
 * to it: the approval is only in the child's transcript snapshot, which loads
 * into the child's conversation once that conversation is bound to the
 * child's connection. Wired as the connections provider wires it — the real
 * intake and runtime store, a child living under its own connection id — so
 * the delegation row reads the request with no view of the child mounted.
 */

const TASK = "7bd4d6ff-0000-4000-8000-000000000001"
const CHILD = "child-conn-1"
const CHILD_CONVERSATION = 99

const APPROVAL: AgentRequest = {
  request_id: "req-1",
  response_route: "live",
  type: "approval",
  subject: "tool",
  title: "Run bash",
  options: [
    {
      option_id: "allow",
      label: "Allow",
      intent: { action: "allow", scope: "once" },
    },
  ],
}

const h = vi.hoisted(() => ({
  handler: null as
    | ((envelope: EventEnvelope, delivery?: AcpEventDelivery) => void)
    | null,
  actions: null as unknown,
  store: null as unknown,
}))

vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => h.actions,
  useAcpEvent: (
    handler: (envelope: EventEnvelope, delivery?: AcpEventDelivery) => void
  ) => {
    h.handler = handler
  },
  useOptionalConnectionStore: () => h.store,
}))

/** The connections provider's routing, as far as a child needs it: the
 *  key → conversation bindings, the attached children, and the intake that
 *  loads a bound child's snapshot. */
function host() {
  const views = new Map<string, number>()
  const connections = new Map<string, unknown>()
  let resolveFetch: (snapshot: TranscriptSnapshot) => void = () => {}
  const fetchSnapshot = vi.fn(
    () =>
      new Promise<TranscriptSnapshot>((resolve) => {
        resolveFetch = resolve
      })
  )
  const runtime = () => useConversationRuntimeStore.getState()
  const intake = new AgentEventIntake({
    conversationsOf: (connectionId) => {
      const bound = views.get(connectionId)
      return connections.has(connectionId) && bound != null ? [bound] : []
    },
    fetchSnapshot,
    setTranscript: (conversationId, transcript) =>
      runtime().actions.setTranscript(conversationId, transcript),
    applyEvents: (conversationId, connectionId, batch) =>
      runtime().actions.applyAgentEvents(conversationId, connectionId, batch),
    currentTranscript: (conversationId) =>
      runtime().byConversationId.get(conversationId)?.transcript ?? null,
    onRequestOpened: () => {},
  })
  h.actions = {
    attachDelegationChild: (args: { connectionId: string }) => {
      connections.set(args.connectionId, {
        connectionId: args.connectionId,
        contextKey: args.connectionId,
        agentType: "codex",
        status: "prompting",
        isDelegationChild: true,
      })
      void intake.bind(args.connectionId)
    },
    detachDelegationChild: (connectionId: string) => {
      connections.delete(connectionId)
      intake.release(connectionId)
    },
    bindTranscriptView: (contextKey: string, conversationId: number) => {
      views.set(contextKey, conversationId)
      if (connections.has(contextKey)) void intake.bind(contextKey)
      return () => {
        if (views.get(contextKey) === conversationId) views.delete(contextKey)
      }
    },
  }
  h.store = {
    subscribeKey: () => () => {},
    getConnection: (key: string) => connections.get(key),
  }
  return {
    fetchSnapshot,
    resolveSnapshot: (snapshot: TranscriptSnapshot) =>
      act(async () => resolveFetch(snapshot)),
    dispose: () => intake.dispose(),
  }
}

function Probe() {
  const live = useDelegationTaskLive(TASK, true)
  return (
    <div
      data-testid="live"
      data-request={live.prompts?.permission?.request_id ?? ""}
      data-not-waiting={String(live.notWaiting)}
    />
  )
}

let dispose: (() => void) | null = null

afterEach(() => {
  dispose?.()
  dispose = null
  h.handler = null
  resetConversationRuntimeStore()
})

describe("a sub-agent already parked on an approval when it attaches", () => {
  it("shows the request once its snapshot is in, and never reads as done before", async () => {
    const child = host()
    dispose = child.dispose
    render(
      <DelegationProvider>
        <Probe />
      </DelegationProvider>
    )
    await waitFor(() => expect(h.handler).not.toBeNull())

    // The parent's snapshot re-seeds the running delegation.
    act(() => {
      h.handler!(
        {
          type: "delegation_started",
          parent_connection_id: "parent-conn",
          parent_tool_use_id: "toolu_delegate",
          child_connection_id: CHILD,
          child_conversation_id: CHILD_CONVERSATION,
          agent_type: "codex",
          task_id: TASK,
        } as unknown as EventEnvelope,
        { seededFromSnapshot: true }
      )
    })
    expect(child.fetchSnapshot).toHaveBeenCalledWith(CHILD)

    // Its snapshot is still out: nothing is known yet — not "no request".
    const live = screen.getByTestId("live")
    expect(live).toHaveAttribute("data-request", "")
    expect(live).toHaveAttribute("data-not-waiting", "false")

    await child.resolveSnapshot({
      seq: 4,
      items: [],
      open_requests: [APPROVAL],
      session: {},
    })
    await waitFor(() =>
      expect(screen.getByTestId("live")).toHaveAttribute(
        "data-request",
        "req-1"
      )
    )
    expect(screen.getByTestId("live")).toHaveAttribute(
      "data-not-waiting",
      "false"
    )
  })

  it("reads as not waiting only once a loaded transcript has no request", async () => {
    const child = host()
    dispose = child.dispose
    render(
      <DelegationProvider>
        <Probe />
      </DelegationProvider>
    )
    await waitFor(() => expect(h.handler).not.toBeNull())
    act(() => {
      h.handler!(
        {
          type: "delegation_started",
          parent_connection_id: "parent-conn",
          parent_tool_use_id: "toolu_delegate",
          child_connection_id: CHILD,
          child_conversation_id: CHILD_CONVERSATION,
          agent_type: "codex",
          task_id: TASK,
        } as unknown as EventEnvelope,
        { seededFromSnapshot: true }
      )
    })
    expect(screen.getByTestId("live")).toHaveAttribute(
      "data-not-waiting",
      "false"
    )
    await child.resolveSnapshot({ seq: 4, items: [], session: {} })
    await waitFor(() =>
      expect(screen.getByTestId("live")).toHaveAttribute(
        "data-not-waiting",
        "true"
      )
    )
  })
})
