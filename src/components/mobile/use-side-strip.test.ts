import { act, renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { sideStripOf, useSideStrip } from "./use-side-strip"

afterEach(() => vi.restoreAllMocks())

describe("sideStripOf", () => {
  it("is the one side wide enough for the tabs", () => {
    // An iPhone Duo.
    expect(sideStripOf(0, 84)).toBe("right")
    expect(sideStripOf(84, 0)).toBe("left")
  })

  it("is none on any other phone", () => {
    expect(sideStripOf(0, 0)).toBeNull()
    // A notch in landscape, and an Android phone's side buttons.
    expect(sideStripOf(62, 62)).toBeNull()
    expect(sideStripOf(84, 84)).toBeNull()
    expect(sideStripOf(0, 48)).toBeNull()
  })
})

describe("useSideStrip", () => {
  it("follows the strip across as the phone is turned", () => {
    const widths: Record<string, number> = { left: 0, right: 84 }
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(
      function (this: HTMLElement) {
        return widths[this.dataset.safeSide ?? ""] ?? 0
      }
    )
    let resized = () => {}
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(cb: () => void) {
          resized = cb
        }
        observe() {}
        disconnect() {}
      }
    )
    const { result, unmount } = renderHook(() => useSideStrip())
    expect(result.current).toBe("right")
    widths.left = 84
    widths.right = 0
    act(() => resized())
    expect(result.current).toBe("left")
    unmount()
    expect(document.querySelector("[data-safe-side]")).toBeNull()
    vi.unstubAllGlobals()
  })
})
