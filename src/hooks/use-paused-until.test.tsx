import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { ConversationStop } from "@/lib/agent-contract"
import { CONVERSATION_STOP_CHANGED_EVENT } from "@/lib/api/sources"
import { resetConversationStopsForTest } from "@/stores/conversation-stops-store"

import { usePausedUntil } from "./use-paused-until"

const h = vi.hoisted(() => ({
  list: vi.fn(),
  handlers: new Map<string, (payload: unknown) => void>(),
}))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: async () => null,
  listConversationStops: h.list,
  answerStop: async () => [],
}))
vi.mock("@/lib/platform", () => ({
  subscribe: async (event: string, handler: (payload: unknown) => void) => {
    h.handlers.set(event, handler)
    return () => {}
  },
  onTransportReconnect: () => null,
}))

const UNTIL = "2099-12-28T09:00:00Z"

function stop(more: Partial<ConversationStop>): ConversationStop {
  return {
    conversation_id: 42,
    attempt_id: "turn-1/1",
    instance: "codex",
    reason: "usage_limit",
    until: UNTIL,
    phase: "waiting",
    ...more,
  }
}

const settle = () => act(async () => {})

beforeEach(() => {
  resetConversationStopsForTest()
  h.handlers.clear()
  h.list.mockReset().mockResolvedValue([])
})

describe("usePausedUntil", () => {
  it("follows a conversation into its wait and out of it", async () => {
    h.list.mockResolvedValue([stop({}), stop({ conversation_id: 7 })])
    const { result } = renderHook(() => usePausedUntil(42))
    await settle()
    expect(result.current).toBe(UNTIL)

    h.list.mockResolvedValue([stop({ conversation_id: 7 })])
    await act(async () =>
      h.handlers.get(CONVERSATION_STOP_CHANGED_EVENT)?.({ conversation_id: 42 })
    )
    expect(result.current).toBeNull()
  })

  it("is only about one that goes on by itself", async () => {
    for (const phase of ["asking", "taken"] as const) {
      h.list.mockResolvedValue([stop({ phase })])
      const { result, unmount } = renderHook(() => usePausedUntil(42))
      await settle()
      expect(result.current).toBeNull()
      unmount()
    }
  })

  it("reads nothing for a sub-agent that is done or unknown", async () => {
    const { result } = renderHook(() => usePausedUntil(null))
    await settle()
    expect(result.current).toBeNull()
    expect(h.list).not.toHaveBeenCalled()
  })
})
