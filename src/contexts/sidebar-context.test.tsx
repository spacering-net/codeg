import { act, fireEvent, render, screen } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  SidebarProvider,
  resolveSidebarMinWidth,
  useOptionalSidebarToggle,
  useSidebarContext,
  type SidebarToggleValue,
} from "./sidebar-context"

const env = vi.hoisted(() => ({
  desktop: true,
  narrow: false,
  platform: "macos" as "macos" | "windows" | "linux" | "unknown",
}))

vi.mock("@/lib/platform", () => ({ isDesktop: () => env.desktop }))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => env.narrow }))
vi.mock("@/hooks/use-platform", () => ({
  detectPlatform: () => env.platform,
}))

const STORAGE_KEY = "workspace:left-sidebar"

function Probe() {
  const ctx = useSidebarContext()
  return (
    <>
      <div data-testid="probe" data-min={ctx.minWidth} data-width={ctx.width} />
      {/* What a handle drag past either end asks for. */}
      <button type="button" onClick={() => ctx.setWidth(100)}>
        narrow
      </button>
      <button type="button" onClick={() => ctx.setWidth(1200)}>
        wide
      </button>
    </>
  )
}

function renderProvider() {
  render(
    <SidebarProvider>
      <Probe />
    </SidebarProvider>
  )
  const probe = screen.getByTestId("probe")
  return {
    min: () => Number(probe.dataset.min),
    width: () => Number(probe.dataset.width),
  }
}

describe("sidebar minimum width", () => {
  beforeEach(() => {
    localStorage.clear()
    env.desktop = true
    env.narrow = false
    env.platform = "macos"
  })

  it("never turns the open column into a drawer over a narrow split view", () => {
    function Toggle() {
      const { isOpen, toggle } = useSidebarContext()
      return (
        <button aria-pressed={isOpen} onClick={toggle}>
          sidebar
        </button>
      )
    }
    const tree = () => (
      <SidebarProvider>
        <Toggle />
      </SidebarProvider>
    )
    const view = render(tree())
    const button = screen.getByRole("button")
    expect(button).toHaveAttribute("aria-pressed", "true")
    env.narrow = true
    view.rerender(tree())
    expect(button).toHaveAttribute("aria-pressed", "false")
    fireEvent.click(button)
    expect(button).toHaveAttribute("aria-pressed", "true")
    fireEvent.click(button)
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!)).toMatchObject({
      isOpen: true,
    })
    env.narrow = false
    view.rerender(tree())
    expect(button).toHaveAttribute("aria-pressed", "true")
  })

  // The traffic lights sit at the header's far left on the macOS desktop app
  // only. Sizing every platform's minimum for them is what made the column
  // bottom out 76px wider on Windows than on macOS.
  it.each([
    ["the macOS desktop app", true, "macos", 300],
    ["the Windows desktop app", true, "windows", 224],
    ["the Linux desktop app", true, "linux", 224],
    ["a browser on macOS", false, "macos", 224],
    ["a browser on Windows", false, "windows", 224],
  ] as const)("is %s's own", (_label, desktop, platform, expected) => {
    env.desktop = desktop
    env.platform = platform
    expect(resolveSidebarMinWidth()).toBe(expected)
    expect(renderProvider().min()).toBe(expected)
  })

  it("lets a Windows sidebar keep a width under the macOS minimum", () => {
    env.platform = "windows"
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({ isOpen: true, width: 250 })
    )
    const probe = renderProvider()
    expect(probe.width()).toBe(250)

    fireEvent.click(screen.getByRole("button", { name: "narrow" }))
    expect(probe.width()).toBe(224)
  })

  it("still clamps a macOS sidebar to the traffic-light minimum", () => {
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({ isOpen: true, width: 250 })
    )
    const probe = renderProvider()
    expect(probe.width()).toBe(300)

    fireEvent.click(screen.getByRole("button", { name: "wide" }))
    expect(probe.width()).toBe(900)
  })
})

/** Reports each render's width-free context value. */
function ToggleProbe({
  onRender,
}: {
  onRender: (value: SidebarToggleValue | null) => void
}) {
  onRender(useOptionalSidebarToggle())
  return null
}

describe("the sidebar's width-free context", () => {
  beforeEach(() => {
    localStorage.clear()
    env.desktop = true
    env.platform = "macos"
  })

  it("does not change while the sidebar is resized, only when it opens or closes", () => {
    let renders = 0
    const seen: { value: SidebarToggleValue | null } = { value: null }
    const onRender = (value: SidebarToggleValue | null) => {
      renders += 1
      seen.value = value
    }
    render(
      <SidebarProvider>
        <Probe />
        <ToggleProbe onRender={onRender} />
      </SidebarProvider>
    )
    const before = renders
    const probe = screen.getByTestId("probe")

    // Every drag step sets the width: the width-free consumer stays put.
    fireEvent.click(screen.getByRole("button", { name: "wide" }))
    expect(Number(probe.dataset.width)).toBe(900)
    fireEvent.click(screen.getByRole("button", { name: "narrow" }))
    expect(renders).toBe(before)

    // Opening or closing is what it is for.
    expect(seen.value?.isOpen).toBe(true)
    act(() => seen.value?.toggle())
    expect(seen.value?.isOpen).toBe(false)
    expect(renders).toBe(before + 1)
  })
})
