import { afterEach, expect, it, vi } from "vitest"

import { onTick } from "./ticker"

afterEach(() => vi.unstubAllGlobals())

it("runs everything in one frame, at most 30 times a second", () => {
  let frames: FrameRequestCallback[] = []
  const cancel = vi.fn()
  vi.stubGlobal("requestAnimationFrame", (run: FrameRequestCallback) =>
    frames.push(run)
  )
  vi.stubGlobal("cancelAnimationFrame", cancel)
  const one = vi.fn()
  const two = vi.fn()
  const start = performance.now()
  const stopOne = onTick(one)
  const stopTwo = onTick(two)
  expect(frames).toHaveLength(1)
  // A second on a screen of 60 frames.
  for (let i = 1; i <= 60; i++) {
    const due = frames
    frames = []
    for (const run of due) run(start + (i * 1000) / 60)
  }
  expect(one.mock.calls.length).toBeGreaterThan(27)
  expect(one.mock.calls.length).toBeLessThanOrEqual(31)
  expect(two.mock.calls).toEqual(one.mock.calls)
  stopOne()
  stopOne()
  expect(cancel).not.toHaveBeenCalled()
  stopTwo()
  expect(cancel).toHaveBeenCalledOnce()
})
