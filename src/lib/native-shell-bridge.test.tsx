import { afterEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  theme: vi.fn(() => Promise.resolve()),
  insets: vi.fn(() =>
    Promise.resolve({ top: 24, right: 0, bottom: 16, left: 0 })
  ),
  apply: vi.fn(),
  events: null as ((event: string) => void) | null,
  open: null as ((conversationId: number) => void) | null,
  openConversation: vi.fn(() => Promise.resolve()),
  resumeCarried: vi.fn(),
}))
vi.mock("@/lib/native-shell", () => ({
  reportNativeTheme: h.theme,
  fetchNativeInsets: h.insets,
  applyNativeInsets: h.apply,
  subscribeNativeEvents: (handler: (event: string) => void) => {
    h.events = handler
    return () => {
      h.events = null
    }
  },
  subscribeNativeOpenConversation: (handler: (id: number) => void) => {
    h.open = handler
    return () => {
      h.open = null
    }
  },
}))
vi.mock("@/lib/relay/open-conversation", () => ({
  openConversationFromShell: h.openConversation,
  resumeCarriedConversation: h.resumeCarried,
}))

import {
  followInsetsNatively,
  followNotificationTaps,
  followThemeNatively,
} from "./native-shell-bridge"

afterEach(() => {
  document.documentElement.classList.remove("dark")
  h.theme.mockClear()
  h.insets.mockClear()
  h.apply.mockClear()
  vi.useRealTimers()
})

describe("the page's theme, for the app's bars", () => {
  it("is reported at start and on every change, once each", async () => {
    const stop = followThemeNatively()
    expect(h.theme.mock.calls).toEqual([[false]])
    document.documentElement.classList.add("dark")
    await vi.waitFor(() =>
      expect(h.theme.mock.calls).toEqual([[false], [true]])
    )
    // Another class: the theme did not change.
    document.documentElement.classList.add("something")
    await Promise.resolve()
    expect(h.theme).toHaveBeenCalledTimes(2)
    stop()
    document.documentElement.classList.remove("dark")
    await Promise.resolve()
    expect(h.theme).toHaveBeenCalledTimes(2)
    document.documentElement.classList.remove("something")
  })
})

describe("the app's insets", () => {
  it("are put on the page at start, after a resize and when the app is back", async () => {
    vi.useFakeTimers()
    const stop = followInsetsNatively()
    await vi.advanceTimersByTimeAsync(0)
    expect(h.apply).toHaveBeenCalledTimes(1)
    window.dispatchEvent(new Event("resize"))
    window.dispatchEvent(new Event("resize"))
    await vi.advanceTimersByTimeAsync(200)
    expect(h.insets).toHaveBeenCalledTimes(2)
    h.events?.("tunnel-ready")
    h.events?.("resumed")
    await vi.advanceTimersByTimeAsync(0)
    expect(h.insets).toHaveBeenCalledTimes(3)
    expect(h.apply).toHaveBeenCalledWith({
      top: 24,
      right: 0,
      bottom: 16,
      left: 0,
    })
    stop()
    expect(h.events).toBeNull()
    window.dispatchEvent(new Event("resize"))
    await vi.advanceTimersByTimeAsync(200)
    expect(h.insets).toHaveBeenCalledTimes(3)
  })
})

describe("a tapped push notification", () => {
  it("opens its conversation, after one the home page carried over", () => {
    const stop = followNotificationTaps()
    expect(h.resumeCarried).toHaveBeenCalledTimes(1)
    h.open?.(42)
    expect(h.openConversation.mock.calls).toEqual([[42]])
    stop()
    expect(h.open).toBeNull()
  })
})
