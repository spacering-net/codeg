import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const env = vi.hoisted(() => ({ platform: "windows", desktop: true }))
vi.mock("@/hooks/use-platform", () => ({
  detectPlatform: () => env.platform,
}))
vi.mock("@/lib/transport", () => ({ isDesktop: () => env.desktop }))

const webview = vi.hoisted(() => ({
  handler: null as ((event: { payload: unknown }) => void) | null,
  off: vi.fn(),
  listen: vi.fn(),
}))
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: webview.listen }),
}))

import { pointWithinElement } from "@/components/chat/composer/attachment-files"

import { listenOsDrag, osDragClientPoint, osDragFilePaths } from "./os-drag"

function setDpr(value: number) {
  vi.stubGlobal("devicePixelRatio", value)
}

beforeEach(() => {
  env.platform = "windows"
  env.desktop = true
  webview.handler = null
  webview.off = vi.fn()
  webview.listen.mockReset()
  webview.listen.mockImplementation(async (handler) => {
    webview.handler = handler
    return webview.off
  })
})

afterEach(() => {
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
  document.body.replaceChildren()
})

describe("osDragClientPoint", () => {
  it.each([1, 1.25, 1.5, 2])(
    "scales only the physical position Windows gives (dpr %s)",
    (dpr) => {
      setDpr(dpr)
      const at = { x: 600 * dpr, y: 300 * dpr }
      expect(osDragClientPoint(at)).toEqual({ x: 600, y: 300 })
      for (const platform of ["macos", "linux"]) {
        env.platform = platform
        expect(osDragClientPoint({ x: 600, y: 300 })).toEqual({
          x: 600,
          y: 300,
        })
      }
    }
  )
})

describe("osDragFilePaths", () => {
  it("keeps only absolute paths", () => {
    env.platform = "linux"
    expect(
      osDragFilePaths([
        "https://example.com/a",
        "/home/me/a b.txt",
        "host/share/b.txt",
        "",
      ])
    ).toEqual(["/home/me/a b.txt"])
    env.platform = "windows"
    expect(
      osDragFilePaths(["C:\\a.txt", "d:/b.txt", "\\\\host\\c.txt", "a.txt"])
    ).toEqual(["C:\\a.txt", "d:/b.txt", "\\\\host\\c.txt"])
  })
})

describe("pointWithinElement", () => {
  /** A composer below the middle and a panel on the right, side by side. */
  function layout() {
    const boxes = [
      { name: "composer", left: 300, top: 560, right: 1000, bottom: 880 },
      { name: "panel", left: 1010, top: 40, right: 1440, bottom: 890 },
    ].map(({ name, left, top, right, bottom }) => {
      const element = document.createElement("div")
      element.dataset.name = name
      document.body.append(element)
      const rect = new DOMRect(left, top, right - left, bottom - top)
      element.getBoundingClientRect = () => rect
      return { element, rect }
    })
    vi.spyOn(document, "elementFromPoint").mockImplementation(
      (x, y) =>
        boxes.find(
          ({ rect }) =>
            x >= rect.left &&
            x <= rect.right &&
            y >= rect.top &&
            y <= rect.bottom
        )?.element ?? null
    )
    return (position: { x: number; y: number }) =>
      boxes
        .filter(({ element }) => pointWithinElement(position, element))
        .map(({ element }) => element.dataset.name)
  }

  it("gives a drop on a scaled Windows display to one element only", () => {
    const taken = layout()
    setDpr(1.5)
    expect(taken({ x: 1050, y: 870 })).toEqual(["composer"])
    expect(taken({ x: 1800, y: 900 })).toEqual(["panel"])
    setDpr(1.25)
    expect(taken({ x: 1125, y: 750 })).toEqual(["composer"])
  })

  it("takes the position as it is on macOS and Linux", () => {
    const taken = layout()
    setDpr(2)
    for (const platform of ["macos", "linux"]) {
      env.platform = platform
      expect(taken({ x: 700, y: 600 })).toEqual(["composer"])
      expect(taken({ x: 1200, y: 600 })).toEqual(["panel"])
      // Half of it would be on the composer.
      expect(taken({ x: 1400, y: 1200 })).toEqual([])
    }
  })
})

describe("listenOsDrag", () => {
  it("hears this window's drags until stopped", async () => {
    const handler = vi.fn()
    const stop = listenOsDrag(handler, "test")
    await vi.waitFor(() => expect(webview.handler).not.toBeNull())
    await Promise.resolve()
    webview.handler?.({ payload: { type: "leave" } })
    expect(handler).toHaveBeenCalledWith({ type: "leave" })

    stop()
    expect(webview.off).toHaveBeenCalledTimes(1)
    webview.handler?.({ payload: { type: "leave" } })
    expect(handler).toHaveBeenCalledTimes(1)
  })

  it("lets go of a listener that is ready only after it was stopped", async () => {
    let ready: (off: () => void) => void = () => {}
    webview.listen.mockImplementation(
      () => new Promise((resolve) => (ready = resolve))
    )
    const stop = listenOsDrag(vi.fn(), "test")
    await vi.waitFor(() => expect(webview.listen).toHaveBeenCalled())
    stop()
    ready(webview.off)
    await vi.waitFor(() => expect(webview.off).toHaveBeenCalledTimes(1))
  })

  it("does nothing in a browser", async () => {
    env.desktop = false
    listenOsDrag(vi.fn(), "test")()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(webview.listen).not.toHaveBeenCalled()
  })
})
