import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { useTokenOutputSpeed, type SpeedSample } from "./use-token-output-speed"

function wrote(texts: string[], id = "turn-1"): SpeedSample {
  return { id, texts }
}

let fakeNow = 0

function mount(sample: SpeedSample) {
  return renderHook(
    ({ sample }: { sample: SpeedSample }) => useTokenOutputSpeed(sample),
    { initialProps: { sample } }
  )
}

/** Advance one sample period (or several), keeping the fake clock in step. */
function tick(ms = 500) {
  fakeNow += ms
  act(() => {
    vi.advanceTimersByTime(ms)
  })
}

beforeEach(() => {
  fakeNow = 1000
  vi.useFakeTimers()
  vi.spyOn(performance, "now").mockImplementation(() => fakeNow)
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe("useTokenOutputSpeed", () => {
  it("reports an estimated rate once a sample covers real wall clock", () => {
    // 80 latin chars = 20 tokens, taken as the baseline at mount.
    const { result, rerender } = mount(wrote(["a".repeat(80)]))
    expect(result.current).toBeNull()

    // +200 chars = +50 tokens over the 500ms sample = 100 tok/s.
    rerender({ sample: wrote(["a".repeat(280)]) })
    tick()
    expect(result.current).toBeCloseTo(100)
  })

  it("counts every text the turn holds", () => {
    const { result, rerender } = mount(wrote(["a".repeat(80), "a".repeat(80)]))

    rerender({ sample: wrote(["a".repeat(160), "a".repeat(160)]) })
    tick()
    // 160 new chars = 40 tokens in half a second.
    expect(result.current).toBeCloseTo(80)
  })

  it("keeps the wait for the first token out of the rate", () => {
    // A turn opens empty and the model may think for seconds before its first
    // token. That silence is latency, not slow output: averaged in, a 100 tok/s
    // stream would open at a third of its rate and take seconds to climb.
    const { result, rerender } = mount(wrote([]))
    for (let i = 0; i < 6; i++) tick()
    expect(result.current).toBeNull()

    // 200 latin chars = 50 tokens, all of them produced inside this one 500ms
    // sample — so the first reading is the true 100 tok/s, neither dragged down
    // by the three idle seconds nor thrown away as a bare baseline.
    rerender({ sample: wrote(["a".repeat(200)]) })
    tick()
    expect(result.current).toBeCloseTo(100)
  })

  it("re-seats when another turn takes over", () => {
    // Its texts are swapped in wholesale instead of appended, so the
    // accumulator's cached per-text prefixes can describe unrelated text. The
    // replacement here is longer than what was cached but shares no prefix — if
    // the reading trusted the cache it would measure only the length difference
    // and report a far too small rate.
    const { result, rerender } = mount(wrote(["a".repeat(400)], "turn-1"))

    rerender({ sample: wrote(["b".repeat(800)], "turn-2") })
    tick()
    // The re-seat drops the baseline, so this sample only seeds.
    expect(result.current).toBeNull()

    // 800 → 1200 chars of the new turn's text = 100 new tokens in half a
    // second, i.e. 200 tok/s — not the 100 chars a cache-trusting measure
    // would have seen.
    rerender({ sample: wrote(["b".repeat(1200)], "turn-2") })
    tick()
    expect(result.current).toBeCloseTo(200)
  })

  it("decays through a silent gap instead of freezing the reading", () => {
    // No new content at all — a quiet long-running tool, a retry backoff, or a
    // permission prompt blocking the turn. The reading has to fall.
    const { result, rerender } = mount(wrote(["a".repeat(80)]))
    const stalled = wrote(["a".repeat(280)])
    rerender({ sample: stalled })
    tick()
    expect(result.current).toBeCloseTo(100)

    for (let i = 0; i < 20; i++) tick()
    expect(result.current as number).toBeLessThan(5)
  })

  it("repaints on its own cadence, not on every delta", () => {
    const { result, rerender } = mount(wrote(["a".repeat(80)]))
    rerender({ sample: wrote(["a".repeat(280)]) })
    tick()
    expect(result.current).toBeCloseTo(100)

    // A big jump well inside the sample window: still the previous reading.
    rerender({ sample: wrote(["a".repeat(4000)]) })
    tick(200)
    expect(result.current).toBeCloseTo(100)

    // Past the window, it catches up.
    tick(300)
    expect(result.current as number).toBeGreaterThan(100)
  })

  it("stops sampling while paused and resumes cleanly from current text", () => {
    const initial = wrote(["a".repeat(80)])
    const { result, rerender } = renderHook(
      ({ sample, paused }: { sample: SpeedSample; paused: boolean }) =>
        useTokenOutputSpeed(sample, paused),
      { initialProps: { sample: initial, paused: false } }
    )
    rerender({
      sample: wrote(["a".repeat(280)]),
      paused: false,
    })
    tick()
    expect(result.current).toBeCloseTo(100)

    // Pause: no interval ticks should fire or decay the reading while hidden.
    rerender({
      sample: wrote(["a".repeat(280)]),
      paused: true,
    })
    for (let i = 0; i < 10; i++) tick()
    expect(result.current).toBeCloseTo(100)

    // Resume after a hidden burst: re-seeds on resume rather than spiking from
    // the accumulated hidden text, then measures the new live rate.
    rerender({
      sample: wrote(["a".repeat(4000)]),
      paused: false,
    })
    rerender({
      sample: wrote(["a".repeat(4200)]),
      paused: false,
    })
    tick()
    expect(result.current).toBeCloseTo(100)
  })
})
