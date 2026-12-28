import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { askUntilAnswered, type AskedLink } from "./ask-until-answered"
import type { CallOptions } from "./types"

const LOST = new TypeError("Failed to fetch")

let onBack: Set<() => void>
let closed: boolean
const link: AskedLink = {
  onReconnect: (callback) => {
    onBack.add(callback)
    return () => {
      onBack.delete(callback)
    }
  },
  isUnanswered: (error) => error === LOST,
  isClosed: () => closed,
}
/** The link is there again after it was gone. */
const linkIsBack = () => {
  for (const callback of [...onBack]) callback()
}

const pass = (ms: number) => vi.advanceTimersByTimeAsync(ms)

function asker() {
  return vi.fn<(options: CallOptions) => Promise<string>>()
}

beforeEach(() => {
  vi.useFakeTimers()
  onBack = new Set()
  closed = false
})

afterEach(() => {
  vi.useRealTimers()
})

describe("askUntilAnswered", () => {
  it("asks again while no answer comes, less often and for longer each time", async () => {
    const ask = asker()
      .mockRejectedValueOnce(LOST)
      .mockRejectedValueOnce(LOST)
      .mockResolvedValue("here")
    const answer = askUntilAnswered(ask, link, { timeoutMs: 20_000 })

    await pass(999)
    expect(ask).toHaveBeenCalledTimes(1)
    await pass(1)
    expect(ask).toHaveBeenCalledTimes(2)
    await pass(1_999)
    expect(ask).toHaveBeenCalledTimes(2)
    await pass(1)

    await expect(answer).resolves.toBe("here")
    const limits = ask.mock.calls.map(([options]) => options.timeoutMs)
    expect(limits).toEqual([20_000, 40_000, 60_000])
    // Nothing goes on listening.
    expect(onBack.size).toBe(0)
  })

  it("takes a refusal for the answer it is", async () => {
    const refused = new Error("no such agent")
    const ask = asker().mockRejectedValue(refused)

    await expect(
      askUntilAnswered(ask, link, { timeoutMs: 20_000 })
    ).rejects.toBe(refused)
    expect(ask).toHaveBeenCalledTimes(1)
  })

  it("gives up an ask that went out before the link was gone, and asks again at once", async () => {
    const ask = asker()
      .mockReturnValueOnce(new Promise(() => {}))
      .mockResolvedValue("here")
    const answer = askUntilAnswered(ask, link, { timeoutMs: 20_000 })
    await pass(0)

    linkIsBack()

    await expect(answer).resolves.toBe("here")
    expect(ask.mock.calls[0][0].signal?.aborted).toBe(true)
    expect(ask).toHaveBeenCalledTimes(2)
  })

  it("does not wait out its pause once the network is back", async () => {
    const ask = asker().mockRejectedValueOnce(LOST).mockResolvedValue("here")
    const answer = askUntilAnswered(ask, link, { timeoutMs: 20_000 })
    await pass(0)

    window.dispatchEvent(new Event("online"))

    await expect(answer).resolves.toBe("here")
  })

  it("stops when nobody wants the answer any more", async () => {
    const stop = new AbortController()
    const ask = asker().mockRejectedValue(LOST)
    const answer = askUntilAnswered(ask, link, {
      timeoutMs: 20_000,
      signal: stop.signal,
    }).catch((error: unknown) => error)
    await pass(0)

    stop.abort()

    expect(await answer).toBe(stop.signal.reason)
    await pass(60_000)
    expect(ask).toHaveBeenCalledTimes(1)
  })

  it("still takes the answer of an ask that could not be cut short", async () => {
    const stop = new AbortController()
    let settle: (answer: string) => void = () => {}
    const ask = asker().mockReturnValue(
      new Promise((resolve) => {
        settle = resolve
      })
    )
    const answer = askUntilAnswered(ask, link, {
      timeoutMs: 20_000,
      signal: stop.signal,
    })
    await pass(0)

    stop.abort()
    expect(ask.mock.calls[0][0].signal?.aborted).toBe(true)
    settle("started all the same")

    await expect(answer).resolves.toBe("started all the same")
  })

  it("asks no more once its time is over, also after a sleep", async () => {
    const ask = asker().mockRejectedValue(LOST)
    const answer = askUntilAnswered(ask, link, {
      timeoutMs: 20_000,
      repeatUntil: Date.now() + 10_000,
    }).catch((error: unknown) => error)
    await pass(1_000)
    expect(ask).toHaveBeenCalledTimes(2)

    // The device slept: the clock went on, the timers did not.
    vi.setSystemTime(Date.now() + 3_600_000)
    window.dispatchEvent(new Event("online"))

    expect(await answer).toBe(LOST)
    expect(ask).toHaveBeenCalledTimes(2)
  })

  it("does not go on over a transport that was let go of", async () => {
    closed = true
    const ask = asker().mockRejectedValue(LOST)

    await expect(
      askUntilAnswered(ask, link, { timeoutMs: 20_000 })
    ).rejects.toBe(LOST)
  })
})
