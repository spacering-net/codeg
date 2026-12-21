import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const platform = vi.hoisted(() => ({ desktop: false }))
vi.mock("@/lib/platform", () => ({ isDesktop: () => platform.desktop }))

import {
  homeRoute,
  onHomeRoute,
  prefersMobileUi,
  replaceInto,
  UI_MODE_STORAGE_KEY,
  writeUiModePref,
} from "./mobile-ui"

const DESKTOP_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36"
const IPADOS_UA =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"
const OLD_IPAD_UA =
  "Mozilla/5.0 (iPad; CPU OS 12_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/12.1 Mobile/15E148 Safari/604.1"

function device({
  coarse,
  width,
  ua = DESKTOP_UA,
  touchPoints = 0,
}: {
  coarse: boolean
  width: number
  ua?: string
  touchPoints?: number
}) {
  vi.stubGlobal(
    "matchMedia",
    (query: string) =>
      ({ matches: query === "(pointer: coarse)" && coarse }) as MediaQueryList
  )
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    value: width,
  })
  vi.stubGlobal("navigator", {
    ...navigator,
    userAgent: ua,
    maxTouchPoints: touchPoints,
  })
}

beforeEach(() => {
  platform.desktop = false
  localStorage.removeItem(UI_MODE_STORAGE_KEY)
  delete (window as unknown as { __codegShell?: unknown }).__codegShell
  delete (window as unknown as { __CODEG_MOBILE__?: unknown }).__CODEG_MOBILE__
})
afterEach(() => {
  vi.unstubAllGlobals()
})

describe("prefersMobileUi", () => {
  it.each([
    ["a phone", { coarse: true, width: 390 }, true],
    ["a tablet", { coarse: true, width: 820 }, true],
    ["a large tablet", { coarse: true, width: 1366 }, true],
    ["a narrow mouse window", { coarse: false, width: 390 }, false],
    ["a desktop", { coarse: false, width: 1440 }, false],
    [
      "an iPad with a trackpad (iPadOS UA)",
      { coarse: false, width: 1180, ua: IPADOS_UA, touchPoints: 5 },
      true,
    ],
    [
      "an older iPad UA",
      { coarse: false, width: 1024, ua: OLD_IPAD_UA, touchPoints: 5 },
      true,
    ],
    ["a Mac", { coarse: false, width: 1440, ua: IPADOS_UA }, false],
    [
      "a touch-screen laptop with a mouse",
      { coarse: false, width: 1440, touchPoints: 10 },
      false,
    ],
  ])("on auto follows the device: %s → %s", (_label, dev, expected) => {
    device(dev)
    expect(prefersMobileUi()).toBe(expected)
  })

  it("never in the desktop app", () => {
    device({ coarse: true, width: 390 })
    platform.desktop = true
    writeUiModePref("mobile")
    expect(prefersMobileUi()).toBe(false)
  })

  it("always in a native wrapper", () => {
    device({ coarse: false, width: 1400 })
    ;(window as unknown as { __codegShell?: unknown }).__codegShell = {}
    expect(prefersMobileUi()).toBe(true)
  })

  it("always in the Codeg app, even with the desktop UI picked", () => {
    device({ coarse: false, width: 1400 })
    writeUiModePref("desktop")
    ;(window as unknown as { __CODEG_MOBILE__?: unknown }).__CODEG_MOBILE__ = {
      shell: 1,
    }
    expect(prefersMobileUi()).toBe(true)
  })

  it("follows the person's pick over the device", () => {
    device({ coarse: true, width: 390 })
    writeUiModePref("desktop")
    expect(prefersMobileUi()).toBe(false)
    device({ coarse: false, width: 1400 })
    writeUiModePref("mobile")
    expect(prefersMobileUi()).toBe(true)
    writeUiModePref("auto")
    expect(localStorage.getItem(UI_MODE_STORAGE_KEY)).toBeNull()
  })
})

describe("onHomeRoute", () => {
  it("keeps a workspace address on desktop", () => {
    device({ coarse: false, width: 1400 })
    expect(homeRoute()).toBe("/workspace")
    expect(onHomeRoute("/workspace?pa=assistants")).toBe(
      "/workspace?pa=assistants"
    )
  })

  it("moves it onto /mobile, query kept, on a phone", () => {
    device({ coarse: true, width: 390 })
    expect(onHomeRoute("/workspace?pa=assistants")).toBe(
      "/mobile?pa=assistants"
    )
    expect(onHomeRoute("/workspace")).toBe("/mobile")
    expect(onHomeRoute("/workspace/")).toBe("/mobile")
    expect(onHomeRoute("/workspace#x")).toBe("/mobile#x")
    // Not the workspace: left alone.
    expect(onHomeRoute("/workspaces")).toBe("/workspaces")
    expect(onHomeRoute("/settings")).toBe("/settings")
  })
})

describe("replaceInto", () => {
  it("routes within the app, but loads /mobile in full", () => {
    const router = vi.fn()
    const replace = vi.fn()
    vi.stubGlobal("location", { ...window.location, replace })
    replaceInto("/workspace?x=1", router)
    expect(router).toHaveBeenCalledWith("/workspace?x=1")
    replaceInto("/mobile?srn=ok", router)
    expect(replace).toHaveBeenCalledWith("/mobile?srn=ok")
    expect(router).toHaveBeenCalledTimes(1)
  })
})
