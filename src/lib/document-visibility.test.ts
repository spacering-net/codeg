import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import {
  isDocumentVisible,
  subscribeDocumentVisibility,
  useDocumentVisible,
} from "./document-visibility"

function setVisibilityState(state: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  })
  document.dispatchEvent(new Event("visibilitychange"))
}

describe("document-visibility", () => {
  afterEach(() => {
    cleanup()
    delete (document as { visibilityState?: DocumentVisibilityState })
      .visibilityState
    vi.restoreAllMocks()
  })

  it("tracks visibilityState", () => {
    expect(isDocumentVisible()).toBe(true)
    const { result, unmount } = renderHook(() => useDocumentVisible())
    expect(result.current).toBe(true)

    act(() => setVisibilityState("hidden"))
    expect(result.current).toBe(false)

    act(() => setVisibilityState("visible"))
    expect(result.current).toBe(true)

    unmount()
  })

  it("shares a single document listener across subscribers and cleans up on last release", () => {
    const addSpy = vi.spyOn(document, "addEventListener")
    const removeSpy = vi.spyOn(document, "removeEventListener")
    const a = vi.fn()
    const b = vi.fn()

    const unsubA = subscribeDocumentVisibility(a)
    const unsubB = subscribeDocumentVisibility(b)

    const visAdds = addSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    expect(visAdds).toHaveLength(1)

    act(() => setVisibilityState("hidden"))
    expect(a).toHaveBeenCalledTimes(1)
    expect(b).toHaveBeenCalledTimes(1)

    unsubA()
    expect(
      removeSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    ).toHaveLength(0)

    unsubB()
    expect(
      removeSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    ).toHaveLength(1)
  })
})
