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

function device({ coarse, width }: { coarse: boolean; width: number }) {
  vi.stubGlobal(
    "matchMedia",
    (query: string) =>
      ({ matches: query === "(pointer: coarse)" && coarse }) as MediaQueryList
  )
  Object.defineProperty(window, "innerWidth", {
    configurable: true,
    value: width,
  })
}

beforeEach(() => {
  platform.desktop = false
  localStorage.removeItem(UI_MODE_STORAGE_KEY)
  delete (window as unknown as { __codegShell?: unknown }).__codegShell
})
afterEach(() => {
  vi.unstubAllGlobals()
})

describe("prefersMobileUi", () => {
  it.each([
    [{ coarse: true, width: 390 }, true],
    [{ coarse: true, width: 820 }, false],
    [{ coarse: false, width: 390 }, false],
  ])("on auto follows the device %o → %s", (dev, expected) => {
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
