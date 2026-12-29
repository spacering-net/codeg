import { act, renderHook } from "@testing-library/react"
import type { ReactNode } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import {
  StaticDelegationProvider,
  type DelegationBinding,
} from "@/contexts/delegation-context"
import type { AgentEvent, BackgroundTaskKind, Item } from "@/lib/agent-contract"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime/store"
import { transcriptFromSnapshot } from "@/stores/conversation-runtime/transcript"

import { useDelegationCardModel } from "./use-delegation-card-model"

const h = vi.hoisted(() => ({ pausedUntil: null as string | null }))
vi.mock("@/hooks/use-paused-until", () => ({
  usePausedUntil: () => h.pausedUntil,
}))

const CHILD = 42
const CONNECTION = "child-conn"

const BINDING: DelegationBinding = {
  parentConnectionId: "parent-conn",
  parentToolUseId: "call-1",
  childConnectionId: CONNECTION,
  childConversationId: CHILD,
  agentType: "codex",
  status: "running",
  task: "start the server",
  taskId: "task-1",
  assistantId: null,
  assistantName: null,
  botUid: null,
}

/** The card's status, with the child's binding as `binding` says. */
function statusOf(binding: Partial<DelegationBinding> = {}) {
  const bound = { ...BINDING, ...binding }
  const wrapper = ({ children }: { children: ReactNode }) => (
    <StaticDelegationProvider
      value={{
        findByParentToolUseId: () => bound,
        findByChildConversationId: () => bound,
        findByTaskId: () => bound,
        bindingsForParent: () => [bound],
      }}
    >
      {children}
    </StaticDelegationProvider>
  )
  const { result } = renderHook(
    () => useDelegationCardModel({ parentToolUseId: "call-1" }),
    { wrapper }
  )
  return () => result.current.status
}

function command(
  status: Item["status"],
  kind: BackgroundTaskKind = "shell"
): Item {
  return {
    id: "command-1",
    turn_id: "t1",
    type: "background_task",
    status,
    task_id: "b1",
    kind,
    name: "npm run dev",
  }
}

/** The child has ended its turn and left `item`. */
function childReplied(item: Item, connectionId: string | null = CONNECTION) {
  const transcript = transcriptFromSnapshot(
    {
      seq: 10,
      turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" }],
      items: [item],
      session: {},
    },
    connectionId
  )
  const { actions } = useConversationRuntimeStore.getState()
  act(() => actions.setTranscript(CHILD, transcript))
}

function apply(seq: number, event: AgentEvent) {
  const { actions } = useConversationRuntimeStore.getState()
  act(() => actions.applyAgentEvents(CHILD, CONNECTION, [{ seq, event }]))
}

afterEach(() => {
  resetConversationRuntimeStore()
  h.pausedUntil = null
})

describe("useDelegationCardModel", () => {
  it("tells a child whose command outlives its reply from one at work", () => {
    childReplied(command("in_progress"))
    const status = statusOf()
    expect(status()).toBe("replied")
    // The agent begins a turn by itself.
    apply(11, { type: "turn.started", turn_id: "t2", attempt: 1 })
    expect(status()).toBe("running")
    apply(12, {
      type: "turn.completed",
      turn_id: "t2",
      attempt: 1,
      stop_reason: "end_turn",
    })
    expect(status()).toBe("replied")
    apply(13, { type: "item.upsert", item: command("completed") })
    expect(status()).toBe("running")
  })

  it("says so only while the task runs", () => {
    childReplied(command("in_progress"))
    expect(statusOf({ status: "ok" })()).toBe("ok")
    h.pausedUntil = "2099-12-28T09:00:00Z"
    expect(statusOf()()).toBe("running")
  })

  it("takes nothing but a live child's commands for it", () => {
    childReplied(command("in_progress", "agent"))
    expect(statusOf()()).toBe("running")
    childReplied(command("in_progress"), null)
    expect(statusOf()()).toBe("running")
  })
})
