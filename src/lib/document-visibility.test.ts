import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import {
  isDocumentVisible,
  observeWindowHiddenAttribute,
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
    document.documentElement.removeAttribute("data-window-hidden")
    vi.restoreAllMocks()
  })

  it("tracks visibilityState and toggles data-window-hidden on <html>", () => {
    expect(isDocumentVisible()).toBe(true)
    const { result, unmount } = renderHook(() => useDocumentVisible())
    expect(result.current).toBe(true)
    expect(document.documentElement.hasAttribute("data-window-hidden")).toBe(
      false
    )

    act(() => setVisibilityState("hidden"))
    expect(result.current).toBe(false)
    expect(document.documentElement.hasAttribute("data-window-hidden")).toBe(
      true
    )

    act(() => setVisibilityState("visible"))
    expect(result.current).toBe(true)
    expect(document.documentElement.hasAttribute("data-window-hidden")).toBe(
      false
    )

    unmount()
  })

  it("shares a single document listener across subscribers and cleans up on last release", () => {
    const addSpy = vi.spyOn(document, "addEventListener")
    const removeSpy = vi.spyOn(document, "removeEventListener")

    const unsubA = subscribeDocumentVisibility(() => {})
    const unsubB = observeWindowHiddenAttribute()

    const visAdds = addSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    expect(visAdds).toHaveLength(1)

    act(() => setVisibilityState("hidden"))
    expect(document.documentElement.hasAttribute("data-window-hidden")).toBe(
      true
    )

    unsubA()
    expect(
      removeSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    ).toHaveLength(0)

    unsubB()
    expect(
      removeSpy.mock.calls.filter(([t]) => t === "visibilitychange")
    ).toHaveLength(1)
    expect(document.documentElement.hasAttribute("data-window-hidden")).toBe(
      false
    )
  })
})
