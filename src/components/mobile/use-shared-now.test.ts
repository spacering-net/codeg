import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { useSharedNow } from "./use-shared-now"

let hidden = false

beforeEach(() => {
  hidden = false
  Object.defineProperty(document, "hidden", {
    configurable: true,
    get: () => hidden,
  })
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
  // Back to jsdom's own (on the prototype).
  delete (document as { hidden?: boolean }).hidden
})

function setHidden(next: boolean) {
  hidden = next
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"))
  })
}

describe("useSharedNow", () => {
  it("runs one clock for every reader, only while something reads it", () => {
    const base = vi.getTimerCount()
    const a = renderHook(useSharedNow)
    const b = renderHook(useSharedNow)
    expect(vi.getTimerCount()).toBe(base + 1)
    const start = a.result.current
    act(() => vi.advanceTimersByTime(30_000))
    expect(a.result.current).toBeGreaterThanOrEqual(start + 30_000)
    expect(b.result.current).toBe(a.result.current)
    a.unmount()
    expect(vi.getTimerCount()).toBe(base + 1)
    b.unmount()
    expect(vi.getTimerCount()).toBe(base)
  })

  it("stops while the page is hidden and ticks at once on its return", () => {
    const base = vi.getTimerCount()
    const { result, unmount } = renderHook(useSharedNow)
    setHidden(true)
    expect(vi.getTimerCount()).toBe(base)
    const before = result.current
    act(() => vi.advanceTimersByTime(90_000))
    expect(result.current).toBe(before)
    setHidden(false)
    expect(result.current).toBeGreaterThanOrEqual(before + 90_000)
    expect(vi.getTimerCount()).toBe(base + 1)
    unmount()
  })
})
