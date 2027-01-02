import { act, cleanup, render, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { ConversationStop } from "@/lib/agent-contract"
import {
  CONVERSATION_STOP_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
} from "@/lib/api/sources"

const h = vi.hoisted(() => ({
  get: vi.fn(),
  list: vi.fn(),
  answer: vi.fn(),
  handlers: new Map<string, (payload: unknown) => void>(),
  reconnect: null as (() => void) | null,
}))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: h.get,
  listConversationStops: h.list,
  answerStop: h.answer,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: (event: string, handler: (payload: unknown) => void) => {
    h.handlers.set(event, handler)
    return Promise.resolve(() => h.handlers.delete(event))
  },
  onTransportReconnect: (handler: () => void) => {
    h.reconnect = handler
    return () => {
      h.reconnect = null
    }
  },
}))

import {
  answerConversationStop,
  resetConversationStopsForTest,
  useConversationStop,
  useNewlyAsking,
  useStoppedConversations,
  useStopPhase,
  waitsUntil,
} from "./conversation-stops-store"

function stop(
  id: number,
  more: Partial<ConversationStop> = {}
): ConversationStop {
  return {
    conversation_id: id,
    attempt_id: `attempt-${id}`,
    instance: "codex",
    reason: "usage_limit",
    phase: "asking",
    ...more,
  }
}

const settle = () => act(async () => {})
const emit = (event: string, payload: unknown) =>
  act(async () => h.handlers.get(event)?.(payload))
const changed = (id: number) =>
  emit(CONVERSATION_STOP_CHANGED_EVENT, { conversation_id: id })

beforeEach(() => {
  h.get.mockReset().mockResolvedValue(null)
  h.list.mockReset().mockResolvedValue([])
  h.answer.mockReset()
  h.handlers.clear()
})
afterEach(() => {
  cleanup()
  resetConversationStopsForTest()
})

describe("a conversation on screen", () => {
  it("reads its stop, and again each time it changes", async () => {
    h.get.mockResolvedValue(stop(5))
    const { result } = renderHook(() => useConversationStop(5))
    expect(result.current).toBeNull()
    await settle()
    expect(result.current).toEqual(stop(5))

    // Answered on another device.
    h.get.mockResolvedValue(null)
    await changed(5)
    expect(result.current).toBeNull()
  })

  it("reads nothing about another one, or for a draft", async () => {
    const { result } = renderHook(() => useConversationStop(5))
    renderHook(() => useConversationStop(null))
    await settle()
    h.get.mockClear()
    await changed(6)
    expect(h.get).not.toHaveBeenCalled()
    expect(result.current).toBeNull()
  })

  it("never lets a slow answer replace a newer one", async () => {
    let answerFirst: (value: ConversationStop | null) => void = () => {}
    h.get.mockReturnValueOnce(
      new Promise((resolve) => {
        answerFirst = resolve
      })
    )
    const { result } = renderHook(() => useConversationStop(5))
    await settle()
    h.get.mockResolvedValueOnce(stop(5, { phase: "taken" }))
    await changed(5)
    await act(async () => answerFirst(stop(5)))
    expect(result.current?.phase).toBe("taken")
  })

  it("looks again for what it could go on with when that agent's sources change", async () => {
    h.get.mockResolvedValue(stop(5))
    renderHook(() => useConversationStop(5))
    await settle()
    h.get.mockClear()
    await emit(SOURCES_CHANGED_EVENT, { kind: "claude_code" })
    expect(h.get).not.toHaveBeenCalled()
    await emit(SOURCES_CHANGED_EVENT, { kind: "codex" })
    expect(h.get).toHaveBeenCalledExactlyOnceWith(5)
  })

  it("looks again when they change before its first answer is here", async () => {
    let answerFirst: (value: ConversationStop | null) => void = () => {}
    h.get.mockReturnValueOnce(
      new Promise((resolve) => {
        answerFirst = resolve
      })
    )
    const { result } = renderHook(() => useConversationStop(5))
    await settle()
    const offers = [{ instance: "codex@work", carried: "native" as const }]
    h.get.mockResolvedValueOnce(stop(5, { offers }))
    await emit(SOURCES_CHANGED_EVENT, { kind: "codex" })
    expect(h.get).toHaveBeenCalledTimes(2)
    await act(async () => answerFirst(stop(5)))
    expect(result.current).toEqual(stop(5, { offers }))

    // One that isn't stopped has nothing to look for.
    h.get.mockResolvedValue(null)
    await changed(5)
    h.get.mockClear()
    await emit(SOURCES_CHANGED_EVENT, { kind: "codex" })
    expect(h.get).not.toHaveBeenCalled()
  })

  it("isn't shown as it was once it comes back on screen", async () => {
    h.get.mockResolvedValue(stop(5))
    const other = renderHook(() => useConversationStop(6))
    const { unmount } = renderHook(() => useConversationStop(5))
    await settle()
    unmount()
    await changed(5)
    h.get.mockReturnValue(new Promise(() => {}))
    const again = renderHook(() => useConversationStop(5))
    await settle()
    expect(again.result.current).toBeNull()
    other.unmount()
  })

  it("is read again after the connection to Codeg was lost", async () => {
    const { result } = renderHook(() => useConversationStop(5))
    await settle()
    h.get.mockResolvedValue(stop(5))
    await act(async () => h.reconnect?.())
    expect(result.current).toEqual(stop(5))
  })
})

describe("answering one", () => {
  it("has read what came of it by the time it resolves", async () => {
    h.get.mockResolvedValue(stop(5))
    const { result } = renderHook(() => useConversationStop(5))
    await settle()
    h.answer.mockResolvedValue([{ conversation_id: 5, done: true }])
    h.get.mockResolvedValue(null)
    await act(async () => {
      await expect(
        answerConversationStop({
          conversationId: 5,
          attemptId: "attempt-5",
          action: { type: "retry" },
        })
      ).resolves.toEqual([{ conversation_id: 5, done: true }])
    })
    expect(result.current).toBeNull()
  })

  it("reads it again also when the answer failed", async () => {
    renderHook(() => useConversationStop(5))
    await settle()
    h.get.mockClear()
    h.answer.mockRejectedValue(new Error("gone"))
    await act(async () => {
      await expect(
        answerConversationStop({
          conversationId: 5,
          attemptId: "attempt-5",
          action: { type: "retry" },
        })
      ).rejects.toThrow("gone")
    })
    expect(h.get).toHaveBeenCalledExactlyOnceWith(5)
  })
})

describe("all of them", () => {
  it("are listed by conversation and read again when one changes", async () => {
    h.list.mockResolvedValue([stop(5), stop(6, { phase: "waiting" })])
    const list = renderHook(() => useStoppedConversations())
    const phase = renderHook(() => useStopPhase(6))
    await settle()
    expect(Object.keys(list.result.current)).toEqual(["5", "6"])
    expect(phase.result.current).toBe("waiting")

    h.list.mockResolvedValue([stop(5)])
    await changed(6)
    expect(phase.result.current).toBeNull()
  })

  it("are read once more, not once each, when several change at once", async () => {
    renderHook(() => useStoppedConversations())
    await settle()
    h.list.mockClear()
    await act(async () => {
      const tell = h.handlers.get(CONVERSATION_STOP_CHANGED_EVENT)
      for (const id of [5, 6, 7, 8]) tell?.({ conversation_id: id })
    })
    expect(h.list).toHaveBeenCalledTimes(2)
  })
})

describe("telling of a stop that begins to ask", () => {
  async function mountNotices() {
    const onAsk = vi.fn()
    const Notices = () => {
      useNewlyAsking(onAsk)
      return null
    }
    render(<Notices />)
    await settle()
    return onAsk
  }

  it("leaves out those that asked before it was there", async () => {
    h.list.mockResolvedValue([stop(5)])
    const onAsk = await mountNotices()
    expect(onAsk).not.toHaveBeenCalled()
    h.list.mockResolvedValue([stop(5), stop(6)])
    await changed(6)
    expect(onAsk).toHaveBeenCalledExactlyOnceWith(stop(6))
  })

  it("says nothing of one that waits, until it asks after all", async () => {
    const onAsk = await mountNotices()
    h.list.mockResolvedValue([stop(5, { phase: "waiting" })])
    await changed(5)
    expect(onAsk).not.toHaveBeenCalled()
    h.list.mockResolvedValue([stop(5)])
    await changed(5)
    expect(onAsk).toHaveBeenCalledTimes(1)
  })

  it("tells of the next stop of the same conversation too", async () => {
    const onAsk = await mountNotices()
    h.list.mockResolvedValue([stop(5)])
    await changed(5)
    await changed(5)
    expect(onAsk).toHaveBeenCalledTimes(1)
    h.list.mockResolvedValue([stop(5, { attempt_id: "later" })])
    await changed(5)
    expect(onAsk).toHaveBeenCalledTimes(2)
  })
})

describe("waitsUntil", () => {
  it("is the time a waiting one goes on", () => {
    const until = "2026-12-26T14:30:00Z"
    expect(waitsUntil(stop(5, { phase: "waiting", until }))).toBe(until)
    // It looks whether it can go on by now.
    expect(waitsUntil(stop(5, { phase: "waiting" }))).toBeNull()
    expect(waitsUntil(stop(5, { until }))).toBeNull()
    expect(waitsUntil(undefined)).toBeNull()
  })
})
