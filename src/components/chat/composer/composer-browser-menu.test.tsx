import { act, renderHook, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { PageHandoff } from "@/lib/browser/types"
import {
  ATTACH_PAGE_TO_SESSION_EVENT,
  type AttachPageToSessionDetail,
} from "@/lib/session-attachment-events"

const surface = vi.hoisted(() => ({
  available: true as boolean,
  placement: "tab" as "tab" | "drawer" | null,
  openPage: vi.fn(),
  withLivePage: vi.fn(
    async (action: (backendTabId: string) => unknown | Promise<unknown>) => {
      await action("backend-1")
      return true
    }
  ),
}))
vi.mock("@/hooks/use-browser-surface", () => ({
  useBrowserSurface: () => surface,
}))

const api = vi.hoisted(() => ({
  pick: vi.fn(),
  pickCancel: vi.fn(),
  capture: vi.fn(),
  console: vi.fn(),
}))
vi.mock("@/lib/browser/browser-api", () => ({
  browserPickElement: api.pick,
  browserPickCancel: api.pickCancel,
  browserPageCapture: api.capture,
  browserPageConsole: api.console,
}))

const toastMock = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: toastMock }))

import {
  useComposerBrowserHandoff,
  type ComposerBrowserTarget,
} from "./composer-browser-menu"

function handoff(over: Partial<PageHandoff> = {}): PageHandoff {
  return {
    cancelled: false,
    label: "",
    text: "Captured from a web page…",
    url: "https://example.com/orders",
    count: 0,
    ...over,
  }
}

const listeners: Array<(event: Event) => void> = []

/** Stand in for a mounted composer: record what arrives and acknowledge it the
 *  way both composers do. */
function captureAttachEvents(accept = true): AttachPageToSessionDetail[] {
  const seen: AttachPageToSessionDetail[] = []
  const listener = (event: Event) => {
    const detail = (event as CustomEvent<AttachPageToSessionDetail>).detail
    seen.push(detail)
    if (accept) detail.accepted = true
  }
  window.addEventListener(ATTACH_PAGE_TO_SESSION_EVENT, listener)
  listeners.push(listener)
  return seen
}

function wrapper({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {children}
    </NextIntlClientProvider>
  )
}

const target: ComposerBrowserTarget = { id: "tab-1", tabId: "tab-1" }

function mount(t = target) {
  return renderHook(() => useComposerBrowserHandoff(t), { wrapper })
}

describe("the composer's Browser hand-offs", () => {
  beforeEach(() => {
    surface.available = true
    surface.placement = "tab"
    surface.openPage.mockClear()
    surface.withLivePage.mockClear()
    surface.withLivePage.mockImplementation(async (action) => {
      await action("backend-1")
      return true
    })
    for (const fn of [
      api.pick,
      api.pickCancel,
      api.capture,
      api.console,
      toastMock.success,
      toastMock.error,
      toastMock.info,
    ]) {
      fn.mockClear()
    }
    api.pickCancel.mockResolvedValue(undefined)
  })
  afterEach(() => {
    for (const listener of listeners.splice(0)) {
      window.removeEventListener(ATTACH_PAGE_TO_SESSION_EVENT, listener)
    }
  })

  it("picks an element and hands it to the composer that asked", async () => {
    const seen = captureAttachEvents()
    api.pick.mockResolvedValue(
      handoff({ label: "button#export", text: "- element: button#export" })
    )
    const { result } = mount()

    await act(async () => {
      result.current.pick()
    })

    await waitFor(() => expect(seen).toHaveLength(1))
    // It acted on the page the surface had (or opened), not on an id of its
    // own invention.
    expect(api.pick).toHaveBeenCalledWith("backend-1")
    expect(seen[0].targetTabId).toBe("tab-1")
    expect(seen[0].tabId).toBe("tab-1")
    // The page's own name for the element, not one of ours.
    expect(seen[0].label).toBe("button#export")
    expect(seen[0].uri).toBe("https://example.com/orders")
    expect(toastMock.success).toHaveBeenCalledWith("Added to the chat")
    expect(result.current.picking).toBe(false)
  })

  it("addresses the box by its own key when it is not a conversation", async () => {
    const seen = captureAttachEvents()
    api.capture.mockResolvedValue(handoff())
    const { result } = mount({ id: "personal-agent:7" })

    await act(async () => {
      result.current.screenshot()
    })

    await waitFor(() => expect(seen).toHaveLength(1))
    expect(seen[0].targetTabId).toBe("personal-agent:7")
    // There is no conversation tab to name.
    expect(seen[0].tabId).toBeUndefined()
    expect(seen[0].label).toBe("Page screenshot")
    expect(api.capture).toHaveBeenCalledWith("backend-1")
  })

  it("asks for the assistant's own panel, whatever the route decides", async () => {
    // The assistant's box names the panel it draws in: the route answers "tab"
    // there (the file column is mounted under the page), and a page opened or
    // armed on that column is a page painted behind the assistant.
    api.pick.mockResolvedValue(handoff({ label: "button#export" }))
    const { result } = mount({ id: "personal-agent:7", placement: "drawer" })

    await act(async () => {
      result.current.pick()
    })

    await waitFor(() => expect(api.pick).toHaveBeenCalled())
    expect(surface.withLivePage).toHaveBeenCalledWith(expect.any(Function), {
      prefer: "drawer",
    })
  })

  it("says so when no composer took the page", async () => {
    captureAttachEvents(false)
    api.capture.mockResolvedValue(handoff())
    const { result } = mount()

    await act(async () => {
      result.current.screenshot()
    })

    expect(toastMock.success).not.toHaveBeenCalled()
    expect(toastMock.error).toHaveBeenCalledWith(
      "That conversation is no longer open"
    )
  })

  it("sends what the page printed, counted", async () => {
    const seen = captureAttachEvents()
    api.console.mockResolvedValue(handoff({ count: 3 }))
    const { result } = mount()

    await act(async () => {
      result.current.sendConsole()
    })
    await waitFor(() => expect(seen).toHaveLength(1))
    // Only what the page printed, not the whole ring: the person asked for
    // errors.
    expect(api.console).toHaveBeenCalledWith("backend-1", true)
    expect(seen[0].label).toBe("3 console errors")
  })

  it("does not claim to have sent an empty console", async () => {
    const seen = captureAttachEvents()
    api.console.mockResolvedValue(handoff({ count: 0 }))
    const { result } = mount()

    await act(async () => {
      result.current.sendConsole()
    })

    expect(seen).toHaveLength(0)
    expect(toastMock.info).toHaveBeenCalledWith(
      "This page has printed no errors"
    )
    expect(toastMock.success).not.toHaveBeenCalled()
  })

  it("opens a tab where there is a place for one, and says so where there is not", async () => {
    const { result } = mount()
    act(() => result.current.openTab())
    expect(surface.openPage).toHaveBeenCalledTimes(1)
    expect(toastMock.error).not.toHaveBeenCalled()

    surface.placement = null
    act(() => result.current.openTab())
    expect(surface.openPage).toHaveBeenCalledTimes(1)
    expect(toastMock.error).toHaveBeenCalledWith(
      "This page could not be sent to the chat"
    )
  })

  it("says so when no page could be reached at all", async () => {
    surface.withLivePage.mockResolvedValue(false)
    const { result } = mount()

    await act(async () => {
      result.current.screenshot()
    })

    expect(toastMock.error).toHaveBeenCalledWith(
      "This page could not be sent to the chat"
    )
  })

  it("reports a capture that failed instead of dropping the page", async () => {
    api.capture.mockRejectedValue(new Error("no pixels"))
    const { result } = mount()

    await act(async () => {
      result.current.screenshot()
    })

    expect(toastMock.error).toHaveBeenCalledWith(
      "This page could not be sent to the chat",
      { description: "Error: no pixels" }
    )
  })

  it("shows a pick is armed, and takes it down on Escape", async () => {
    let finish: (value: PageHandoff) => void = () => {}
    api.pick.mockReturnValue(
      new Promise<PageHandoff>((resolve) => {
        finish = resolve
      })
    )
    const { result } = mount()

    act(() => result.current.pick())
    await waitFor(() => expect(result.current.picking).toBe(true))

    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))
    })
    expect(api.pickCancel).toHaveBeenCalledWith("backend-1")

    // The backend answers the pick itself; the section goes back when it does.
    await act(async () => {
      finish(handoff({ cancelled: true, text: "" }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(result.current.picking).toBe(false)
  })

  it("ends an armed pick when the box goes away", async () => {
    api.pick.mockReturnValue(new Promise<PageHandoff>(() => {}))
    const { result, unmount } = mount()

    act(() => result.current.pick())
    await waitFor(() => expect(result.current.picking).toBe(true))
    expect(api.pickCancel).not.toHaveBeenCalled()

    unmount()
    expect(api.pickCancel).toHaveBeenCalledWith("backend-1")
  })
})
