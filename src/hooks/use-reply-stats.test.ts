import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { Item, TurnSummary } from "@/lib/agent-contract"
import type { ReplyStats } from "@/lib/api/reply-stats"
import type { ConnectionStatus } from "@/lib/types"
import {
  transcriptFromSnapshot,
  type ClientTranscript,
} from "@/stores/conversation-runtime/transcript"

const { getReplyStats } = vi.hoisted(() => ({ getReplyStats: vi.fn() }))
vi.mock("@/lib/api/reply-stats", () => ({ getReplyStats }))

import { useReplyStats } from "./use-reply-stats"

/** Turns `t1`… answered by `r1`…, the last one still running when `live`. */
function transcript(
  count: number,
  live = false,
  connectionId: string | null = "c"
): ClientTranscript {
  const turns: TurnSummary[] = []
  const items: Item[] = []
  for (let n = 1; n <= count; n += 1) {
    const turn: TurnSummary = { turn_id: `t${n}`, attempt: 1 }
    if (!live || n < count) turn.stop_reason = "end_turn"
    turns.push(turn)
    items.push({
      id: `r${n}`,
      turn_id: `t${n}`,
      status: "completed",
      type: "assistant_text",
      text: `answer ${n}`,
    })
  }
  return transcriptFromSnapshot(
    { seq: count, turns, items, session: {} },
    connectionId
  )
}

function stats(item_id: string): ReplyStats {
  return { item_id, models: ["m-1"] }
}

function open(
  initial: ClientTranscript | null,
  initialStatus: ConnectionStatus | null = null
) {
  let status = initialStatus
  let shown = initial
  const view = renderHook(() => useReplyStats(7, shown, status))
  return {
    result: view.result,
    rerender: (next: {
      shown?: ClientTranscript
      status?: ConnectionStatus
    }) => {
      shown = next.shown ?? shown
      status = next.status ?? status
      view.rerender()
    },
  }
}

const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))

beforeEach(() => {
  vi.useFakeTimers()
  getReplyStats.mockReset().mockResolvedValue([])
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

describe("useReplyStats", () => {
  it("reads once at open when the newest reply has its numbers", async () => {
    getReplyStats.mockResolvedValue([stats("r1"), stats("r2")])
    const { result, rerender } = open(null)
    await pass(10_000)
    expect(getReplyStats).not.toHaveBeenCalled()

    rerender({ shown: transcript(2) })
    await pass(10_000)
    expect(getReplyStats).toHaveBeenCalledTimes(1)
    expect(getReplyStats).toHaveBeenCalledWith(7, "c")
    expect([...result.current.keys()]).toEqual(["r1", "r2"])
  })

  it("reads again after a turn, until its reply has its numbers", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { result, rerender } = open(transcript(2, true))
    await pass(0)
    const first = result.current
    expect([...first.keys()]).toEqual(["r1"])
    getReplyStats.mockClear()

    rerender({ shown: transcript(2) })
    await pass(1000)
    // Not written down yet: nothing changed, one more read follows.
    expect(getReplyStats).toHaveBeenCalledTimes(1)
    expect(result.current).toBe(first)

    getReplyStats.mockResolvedValue([stats("r1"), stats("r2")])
    await pass(3000)
    expect(getReplyStats).toHaveBeenCalledTimes(2)
    expect([...result.current.keys()]).toEqual(["r1", "r2"])
    expect(result.current.get("r1")).toBe(first.get("r1"))
    await pass(10_000)
    expect(getReplyStats).toHaveBeenCalledTimes(2)
  })

  it("reads by the new items when the transcript's source changes", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { rerender } = open(transcript(1))
    await pass(0)
    rerender({ shown: transcript(1, false, null) })
    await pass(1000)
    expect(getReplyStats).toHaveBeenLastCalledWith(7, null)
  })

  it("leaves out the history that a connection's own copy replaces", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { rerender } = open(transcript(1, false, null))
    // It connects only once the conversation is there.
    await pass(500)
    rerender({ status: "connecting" })
    await pass(1500)
    rerender({ status: "connected" })
    rerender({ shown: transcript(1) })
    await pass(20_000)
    expect(getReplyStats).toHaveBeenCalledExactlyOnceWith(7, "c")
  })

  it("reads the history's when the connection takes long to come up", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { result } = open(transcript(1, false, null), "connecting")
    await pass(4999)
    expect(getReplyStats).not.toHaveBeenCalled()
    await pass(1)
    expect(getReplyStats).toHaveBeenCalledExactlyOnceWith(7, null)
    expect([...result.current.keys()]).toEqual(["r1"])
    await pass(20_000)
    expect(getReplyStats).toHaveBeenCalledTimes(1)
  })

  it("reads the history's soon when no connection is coming", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    open(transcript(1, false, null), "disconnected")
    await pass(999)
    expect(getReplyStats).not.toHaveBeenCalled()
    await pass(1)
    expect(getReplyStats).toHaveBeenCalledExactlyOnceWith(7, null)
  })

  it("reads nothing again for a connection that changes its state", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { rerender } = open(transcript(1), "connected")
    await pass(0)
    rerender({ status: "prompting" })
    await pass(10_000)
    rerender({ status: "connected" })
    await pass(10_000)
    expect(getReplyStats).toHaveBeenCalledTimes(1)
  })

  it("keeps what there is when a read fails", async () => {
    getReplyStats.mockResolvedValue([stats("r1")])
    const { result, rerender } = open(transcript(1))
    await pass(0)
    getReplyStats.mockRejectedValue(new Error("gone"))
    rerender({ shown: transcript(2) })
    await pass(10_000)
    expect(getReplyStats).toHaveBeenCalledTimes(3)
    expect([...result.current.keys()]).toEqual(["r1"])
  })
})
