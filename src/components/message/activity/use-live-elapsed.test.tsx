import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { useSharedNow } from "./use-live-elapsed"

function setDocumentVisibility(state: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  })
  document.dispatchEvent(new Event("visibilitychange"))
}

afterEach(() => {
  cleanup()
  delete (document as { visibilityState?: DocumentVisibilityState })
    .visibilityState
  vi.useRealTimers()
})

describe("useSharedNow", () => {
  // The personal-agent step rows read this clock directly; a minimised window
  // must not keep re-rendering them (and their markdown) every second.
  it("stops ticking while the window is hidden and is current again on return", () => {
    vi.useFakeTimers()
    vi.setSystemTime(200_000)
    let renders = 0
    const { result } = renderHook(() => {
      renders += 1
      return useSharedNow(true)
    })

    act(() => {
      vi.advanceTimersByTime(2_000)
    })
    expect(result.current).toBe(202_000)

    act(() => setDocumentVisibility("hidden"))
    const rendersWhileHidden = renders
    act(() => {
      vi.advanceTimersByTime(10_000)
    })
    expect(renders).toBe(rendersWhileHidden)

    act(() => setDocumentVisibility("visible"))
    expect(result.current).toBe(212_000)
  })

  it("does not tick for a caller that is not live", () => {
    vi.useFakeTimers()
    let renders = 0
    renderHook(() => {
      renders += 1
      return useSharedNow(false)
    })
    const initial = renders
    act(() => {
      vi.advanceTimersByTime(5_000)
    })
    expect(renders).toBe(initial)
  })
})
