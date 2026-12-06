import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it } from "vitest"
import type { LiveMessage } from "@/contexts/acp-connections-context"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import { useVisibleRuntimeSession } from "./use-visible-runtime-session"

function seedSession(cid: number): void {
  const session: ConversationRuntimeSession = {
    conversationId: cid,
    externalId: `ext-${cid}`,
    dbConversationId: cid,
    detail: null,
    detailLoading: false,
    detailError: null,
    acpLoadError: null,
    localTurns: [],
    backgroundTurns: [],
    pendingBackgroundSettlements: [],
    pendingCancelledTurnReports: null,
    optimisticTurns: [],
    liveMessage: null,
    syncState: "idle",
    activeTurnToken: null,
    lastTurnOwned: false,
    liveOwnsActiveTurn: false,
    delegationKickoffText: null,
    sessionStats: null,
    historyAssistantBaseline: null,
    batchBoundaryIndex: null,
    batchBoundaryPrefixHash: null,
    loadingOlderTurns: false,
    olderTurnsPrependEpoch: 0,
    pendingOutOfTurnContent: false,
    pendingCleanup: false,
  }
  useConversationRuntimeStore.setState((prev) => {
    const next = new Map(prev.byConversationId)
    next.set(cid, session)
    return { byConversationId: next }
  })
}

function liveMsg(id: string, text: string): LiveMessage {
  return {
    id,
    role: "assistant",
    content: [{ type: "text", text }],
    startedAt: 1_700_000_000_000,
  }
}

describe("useVisibleRuntimeSession", () => {
  beforeEach(() => {
    resetConversationRuntimeStore()
  })
  afterEach(() => {
    cleanup()
    resetConversationRuntimeStore()
  })

  it("ignores streaming updates while hidden and catches up synchronously on reveal", () => {
    seedSession(10)
    const actions = useConversationRuntimeStore.getState().actions
    let renders = 0

    const { result, rerender } = renderHook(
      ({ cid, live }: { cid: number; live: boolean }) => {
        renders += 1
        return useVisibleRuntimeSession(cid, live)
      },
      { initialProps: { cid: 10, live: true } }
    )

    act(() => actions.setLiveMessage(10, liveMsg("m1", "chunk-1"), true))
    expect(result.current.session?.liveMessage?.content).toEqual([
      { type: "text", text: "chunk-1" },
    ])

    // Hide the tab.
    rerender({ cid: 10, live: false })
    const rendersWhenHidden = renders

    // Stream 20 updates while hidden: zero re-renders.
    act(() => {
      for (let i = 2; i <= 21; i++) {
        actions.setLiveMessage(10, liveMsg("m1", `chunk-${i}`), true)
      }
    })
    expect(renders).toBe(rendersWhenHidden)
    expect(result.current.session?.liveMessage?.content).toEqual([
      { type: "text", text: "chunk-1" },
    ])

    // Reveal the tab: catches up on that exact render with no stale frame.
    rerender({ cid: 10, live: true })
    expect(renders).toBe(rendersWhenHidden + 1)
    expect(result.current.session?.liveMessage?.content).toEqual([
      { type: "text", text: "chunk-21" },
    ])
    expect(result.current.timelineTurns).toHaveLength(1)
  })

  it("refreshes once if conversationId changes while hidden, then stays paused", () => {
    seedSession(1)
    seedSession(2)
    const actions = useConversationRuntimeStore.getState().actions
    act(() => actions.setLiveMessage(2, liveMsg("m2", "on-two"), true))

    let renders = 0
    const { result, rerender } = renderHook(
      ({ cid, live }: { cid: number; live: boolean }) => {
        renders += 1
        return useVisibleRuntimeSession(cid, live)
      },
      { initialProps: { cid: 1, live: false } }
    )

    rerender({ cid: 2, live: false })
    expect(result.current.session?.liveMessage?.content).toEqual([
      { type: "text", text: "on-two" },
    ])

    const afterSwitch = renders
    act(() => actions.setLiveMessage(2, liveMsg("m2", "later-on-two"), true))
    expect(renders).toBe(afterSwitch)
  })
})
