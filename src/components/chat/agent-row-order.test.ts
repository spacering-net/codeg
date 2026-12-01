import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { mergeRowOrder } from "./agent-row-order"
import type { AgentType } from "@/lib/types"

function registry(spec: string): { agent_type: AgentType; enabled: boolean }[] {
  // "a b -x c": one entry per word, `-` marks a disabled agent. The letters
  // stand in for agent types; the merge never looks inside them.
  return spec.split(" ").map((word) => ({
    agent_type: word.replace(/^-/, "") as AgentType,
    enabled: !word.startsWith("-"),
  }))
}

const row = (spec: string) => spec.split(" ") as AgentType[]

describe("mergeRowOrder", () => {
  it("returns null when the drop left the row in its order", () => {
    expect(mergeRowOrder(registry("a b c"), row("a b c"))).toBeNull()
  })

  it("saves the dropped order for a row that shows every agent", () => {
    expect(mergeRowOrder(registry("a b c"), row("c a b"))).toEqual(row("c a b"))
  })

  it("keeps disabled agents in the exact slots they had", () => {
    expect(mergeRowOrder(registry("a -x b -y c"), row("c b a"))).toEqual(
      row("c x b y a")
    )
  })

  it("puts the folded-away agents after the row, in their old order", () => {
    // Row `a b` with `c d` behind the ⋯ button; `b` dragged to the front.
    expect(mergeRowOrder(registry("a b c d"), row("b a"))).toEqual(
      row("b a c d")
    )
  })

  it("saves a pill dropped last before the folded-away agents", () => {
    // `s` is selected but its slot is past the cut, so it sits last on the
    // row: `a b s`, with `c d e` folded away. Dropping `a` at the end must
    // keep it on the row. Putting it into `s`'s old slot, behind `c d e`,
    // would fold it away the moment the drag ended.
    expect(mergeRowOrder(registry("a b c d e s"), row("b s a"))).toEqual(
      row("b s a c d e")
    )
  })

  it("leaves a selected pill past the cut where it was when nothing moved", () => {
    // The row shows `a b s` out of storage order; an aborted drag must not
    // promote `s` ahead of the folded-away agents.
    expect(mergeRowOrder(registry("a b c d e s"), row("a b s"))).toBeNull()
  })

  it("ignores a row agent that was disabled while it was being dragged", () => {
    expect(mergeRowOrder(registry("a -b c"), row("c b a"))).toEqual(
      row("c b a")
    )
    expect(mergeRowOrder(registry("a -b c d"), row("d b a"))).toEqual(
      row("d b a c")
    )
  })
})

vi.mock("@/lib/api", () => ({ acpReorderAgents: vi.fn() }))

describe("enqueueAgentOrderSave", () => {
  // The queue is module state: a fresh module per test keeps one test's
  // stalled save from holding up the next test's.
  async function load() {
    vi.resetModules()
    const api = await import("@/lib/api")
    const queue = await import("./agent-row-order")
    const reorder = vi.mocked(api.acpReorderAgents)
    reorder.mockReset()
    return { ...queue, reorder }
  }
  const flush = () => vi.advanceTimersByTimeAsync(0)

  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it("sends one save at a time, in the order they were queued", async () => {
    const { enqueueAgentOrderSave, reorder } = await load()
    let finishFirst: () => void = () => {}
    reorder.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finishFirst = resolve
      })
    )
    reorder.mockResolvedValue(undefined)

    const first = enqueueAgentOrderSave(row("a b"))
    const second = enqueueAgentOrderSave(row("b a"))
    await flush()
    expect(reorder).toHaveBeenCalledTimes(1)

    finishFirst()
    await expect(first).resolves.toBe("saved")
    await expect(second).resolves.toBe("saved")
    expect(reorder).toHaveBeenNthCalledWith(2, row("b a"))
  })

  it("moves on after a failed save, which still reports its error", async () => {
    const { enqueueAgentOrderSave, reorder } = await load()
    reorder.mockRejectedValueOnce(new Error("disk full"))
    reorder.mockResolvedValue(undefined)

    const first = enqueueAgentOrderSave(row("a b"))
    const second = enqueueAgentOrderSave(row("b a"))
    await expect(first).rejects.toThrow("disk full")
    await second
    expect(reorder).toHaveBeenCalledTimes(2)
  })

  it("gives up on a stalled save a fixed time after it STARTED", async () => {
    const { enqueueAgentOrderSave, reorder, SAVE_QUEUE_STALL_MS } = await load()
    reorder.mockReturnValue(new Promise<void>(() => {}))

    let firstResult: string | null = null
    void enqueueAgentOrderSave(row("a b")).then((result) => {
      firstResult = result
    })
    await vi.advanceTimersByTimeAsync(SAVE_QUEUE_STALL_MS - 5_000)
    // Queued late in the first save's wait: its own clock must not start yet.
    void enqueueAgentOrderSave(row("b a"))
    await vi.advanceTimersByTimeAsync(4_999)
    expect(firstResult).toBeNull()
    expect(reorder).toHaveBeenCalledTimes(1)

    // The first save's stall bound: its caller is released, the next starts.
    await vi.advanceTimersByTimeAsync(1)
    expect(firstResult).toBe("stalled")
    expect(reorder).toHaveBeenCalledTimes(2)

    // A third, queued just after, waits out the SECOND save's own full bound.
    void enqueueAgentOrderSave(row("a b"))
    await vi.advanceTimersByTimeAsync(SAVE_QUEUE_STALL_MS - 1)
    expect(reorder).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(1)
    expect(reorder).toHaveBeenCalledTimes(3)
  })
})
