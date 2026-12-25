import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { Item, TurnSummary } from "@/lib/agent-contract"
import type { ReplyStats } from "@/lib/api/reply-stats"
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

function open(initial: ClientTranscript | null) {
  return renderHook(({ shown }) => useReplyStats(7, shown), {
    initialProps: { shown: initial },
  })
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
    await pass(0)
    expect(getReplyStats).toHaveBeenLastCalledWith(7, null)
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
