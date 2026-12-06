import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { ReactNode } from "react"

import enMessages from "@/i18n/messages/en.json"
import type { PageHandoff } from "@/lib/browser/types"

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

import { ComposerAddMenu } from "./composer-add-menu"

function renderMenu(
  props: Partial<React.ComponentProps<typeof ComposerAddMenu>> = {}
): void {
  const children: ReactNode = (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ComposerAddMenu {...props} />
    </NextIntlClientProvider>
  )
  render(children as React.ReactElement)
}

// jsdom has no `PointerEvent`; Radix reads `button` off the event, so a real
// `MouseEvent` under the pointer-event name is what opens the menu.
async function openAddMenu(name = "Add") {
  const trigger = screen.getByRole("button", { name })
  await act(async () => {
    for (const type of ["pointerdown", "pointerup", "click"]) {
      fireEvent(
        trigger,
        new MouseEvent(type, { bubbles: true, cancelable: true, button: 0 })
      )
    }
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  return trigger
}

/** Open the Browser submenu by its trigger, the way a keyboard does. */
async function openBrowserSection() {
  const sub = screen
    .getByText("Browser tab")
    .closest('[role="menuitem"]') as HTMLElement
  await act(async () => {
    fireEvent.keyDown(sub, { key: "ArrowRight" })
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

async function choose(name: string) {
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name }))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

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
  vi.clearAllMocks()
})

describe("the composer's Browser section", () => {
  it("is there, with every hand-off, where the browser can run", async () => {
    api.console.mockResolvedValue(handoff({ count: 0 }))
    renderMenu({ browserTarget: { id: "tab-1", tabId: "tab-1" } })
    await openAddMenu()
    expect(screen.getByText("Browser tab")).toBeTruthy()

    await openBrowserSection()
    expect(
      screen.getByRole("menuitem", { name: "Open browser tab" })
    ).toBeTruthy()
    expect(
      screen.getByRole("menuitem", { name: "Pick an element…" })
    ).toBeTruthy()
    expect(
      screen.getByRole("menuitem", { name: "Send a screenshot" })
    ).toBeTruthy()
    expect(
      screen.getByRole("menuitem", { name: "Send the console errors" })
    ).toBeTruthy()
  })

  it("is gone where the built-in browser cannot run", async () => {
    surface.available = false
    renderMenu({ browserTarget: { id: "tab-1", tabId: "tab-1" } })
    await openAddMenu()
    expect(screen.queryByText("Browser tab")).toBeNull()
  })

  it("is absent from a composer that cannot take a page", async () => {
    renderMenu()
    await openAddMenu()
    expect(screen.queryByText("Browser tab")).toBeNull()
  })

  // The assistant's box is attachments-only (no quick messages, no slash
  // commands), and still takes a page: the section does not depend on the rest.
  it("is there in an attachments-only box, addressed by the box's own key", async () => {
    renderMenu({ attachOnly: true, browserTarget: { id: "personal-agent:7" } })
    await openAddMenu()
    expect(screen.getByText("Browser tab")).toBeTruthy()
    await openBrowserSection()
    expect(
      screen.getByRole("menuitem", { name: "Pick an element…" })
    ).toBeTruthy()
  })

  it("opens a page from the menu", async () => {
    renderMenu({ browserTarget: { id: "tab-1", tabId: "tab-1" } })
    await openAddMenu()
    // No submenu: opening the browser is a top-level row now.
    await choose("Open browser tab")
    expect(surface.openPage).toHaveBeenCalledTimes(1)
  })

  it("arms a pick, says so on the +, and stays armed until it is told to stop", async () => {
    let finish: (value: PageHandoff) => void = () => {}
    api.pick.mockReturnValue(
      new Promise<PageHandoff>((resolve) => {
        finish = resolve
      })
    )
    renderMenu({ browserTarget: { id: "tab-1", tabId: "tab-1" } })
    const add = await openAddMenu()
    await openBrowserSection()
    await choose("Pick an element…")

    expect(api.pick).toHaveBeenCalledWith("backend-1")
    // The menu that armed it is closed; the "+" says the page is waiting for a
    // click and is where the person goes to see what is going on.
    expect(screen.getByRole("button", { name: "Stop picking" })).toBe(add)

    await openAddMenu("Stop picking")
    await openBrowserSection()
    expect(screen.getByText("Picking…")).toBeTruthy()
    await choose("Stop picking")
    expect(api.pickCancel).toHaveBeenCalledWith("backend-1")

    await act(async () => {
      finish(handoff({ cancelled: true, text: "" }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByRole("button", { name: "Add" })).toBeTruthy()
  })
})
