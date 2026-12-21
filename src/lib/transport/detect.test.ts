import { afterEach, beforeEach, describe, expect, it } from "vitest"

import {
  detectEnvironment,
  isNativeRelayRoute,
  isNativeShell,
  isTauriRuntime,
} from "./detect"

describe("detectEnvironment", () => {
  // jsdom-provided `window` is the only global we tinker with. Snapshot the
  // original `__TAURI_INTERNALS__` (likely undefined) and restore in afterEach.
  let hadInternals: boolean
  let originalInternals: unknown

  beforeEach(() => {
    hadInternals = "__TAURI_INTERNALS__" in window
    originalInternals = (window as unknown as Record<string, unknown>)
      .__TAURI_INTERNALS__
  })

  afterEach(() => {
    const w = window as unknown as Record<string, unknown>
    delete w.__CODEG_MOBILE__
    sessionStorage.clear()
    if (hadInternals) {
      w.__TAURI_INTERNALS__ = originalInternals
    } else {
      delete w.__TAURI_INTERNALS__
    }
  })

  it("returns 'web' by default in jsdom", () => {
    const w = window as unknown as Record<string, unknown>
    delete w.__TAURI_INTERNALS__
    expect(detectEnvironment()).toBe("web")
  })

  it("returns 'tauri' when __TAURI_INTERNALS__ is present", () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
      invoke: () => {},
    }
    expect(detectEnvironment()).toBe("tauri")
  })

  it("returns 'web' inside the mobile app, whose WebView also has Tauri's globals", () => {
    const w = window as unknown as Record<string, unknown>
    w.__TAURI_INTERNALS__ = { invoke: () => {} }
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    expect(isNativeShell()).toBe(true)
    expect(isTauriRuntime()).toBe(false)
    expect(detectEnvironment()).toBe("web")
  })

  it("knows the mobile app reaches this computer through a relay", () => {
    const w = window as unknown as Record<string, unknown>
    sessionStorage.setItem("codeg:native-route", "relay")
    // Only the app's enter page writes it.
    expect(isNativeRelayRoute()).toBe(false)
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    expect(isNativeRelayRoute()).toBe(true)
    sessionStorage.setItem("codeg:native-route", "direct")
    expect(isNativeRelayRoute()).toBe(false)
  })
})
