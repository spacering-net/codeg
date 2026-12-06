import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

// The native window is the only place a Windows build tells the truth about
// being minimised: `document.visibilityState` stays "visible" there. These
// fakes let the test drive the visible and minimised flags directly.
const state = { visible: true, minimized: false }
const listeners: { focus: Array<() => void>; resize: Array<() => void> } = {
  focus: [],
  resize: [],
}

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    isVisible: () => Promise.resolve(state.visible),
    isMinimized: () => Promise.resolve(state.minimized),
    onFocusChanged: (cb: () => void) => {
      listeners.focus.push(cb)
      return Promise.resolve(() => {})
    },
    onResized: (cb: () => void) => {
      listeners.resize.push(cb)
      return Promise.resolve(() => {})
    },
  }),
}))

import {
  __resetFaceMotionForTests,
  holdFaceWhenUnseen,
} from "@/components/personal-agent/bot-face-motion"

/** Let the tracking promise resolve and its reads land. */
async function settle() {
  for (let i = 0; i < 6; i += 1) await Promise.resolve()
  await new Promise((resolve) => setTimeout(resolve, 0))
}

describe("holding a face still while the window is out of sight", () => {
  beforeEach(() => {
    state.visible = true
    state.minimized = false
    listeners.focus.length = 0
    listeners.resize.length = 0
    __resetFaceMotionForTests()
  })
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("marks the face hidden once the window is minimised, and clears it when restored", async () => {
    const el = document.createElement("span")
    const stop = holdFaceWhenUnseen(el)
    await settle()
    expect(el.hasAttribute("data-hidden")).toBe(false)

    state.minimized = true
    state.visible = false
    for (const cb of listeners.resize) cb()
    await settle()
    expect(el.getAttribute("data-hidden")).toBe("")

    state.minimized = false
    state.visible = true
    for (const cb of listeners.resize) cb()
    await settle()
    expect(el.hasAttribute("data-hidden")).toBe(false)

    stop()
    expect(el.hasAttribute("data-hidden")).toBe(false)
  })

  it("keeps drawing while the window is merely out of focus", async () => {
    // A window beside a terminal is on screen: freezing its faces every time
    // the person types elsewhere would read as a broken app, not a thrifty one.
    const el = document.createElement("span")
    const stop = holdFaceWhenUnseen(el)
    await settle()

    for (const cb of listeners.focus) cb()
    await settle()
    expect(el.hasAttribute("data-hidden")).toBe(false)

    stop()
  })

  it("marks it while the document itself is hidden, native state aside", async () => {
    const original = Object.getOwnPropertyDescriptor(
      Document.prototype,
      "visibilityState"
    )
    const el = document.createElement("span")
    const stop = holdFaceWhenUnseen(el)
    try {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      })
      document.dispatchEvent(new Event("visibilitychange"))
      expect(el.getAttribute("data-hidden")).toBe("")
    } finally {
      if (original) Object.defineProperty(document, "visibilityState", original)
      else
        delete (document as unknown as { visibilityState?: string })
          .visibilityState
      stop()
    }
  })
})
