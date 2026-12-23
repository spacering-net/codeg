import { act, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const env = vi.hoisted(() => ({ localDesktop: false }))
const call = vi.hoisted(() =>
  vi.fn<(command: string, args?: unknown) => Promise<null>>(async () => null)
)

vi.mock("@/lib/platform", async () => {
  const actual =
    await vi.importActual<typeof import("@/lib/platform")>("@/lib/platform")
  return { ...actual, isLocalDesktop: () => env.localDesktop }
})
vi.mock("@/lib/transport", async () => {
  const actual =
    await vi.importActual<typeof import("@/lib/transport")>("@/lib/transport")
  return { ...actual, getTransport: () => ({ call }) }
})

import { AppearanceProvider } from "./appearance-provider"
import { useAppearance } from "@/hooks/use-appearance"
import { STORAGE_KEY_UI_FONT_STACK } from "@/lib/appearance-script"

function WidthProbe() {
  const {
    setChatContentWidth,
    setThemeColor,
    setIslandGap,
    setCustomCssEnabled,
  } = useAppearance()
  return (
    <>
      <button onClick={() => setChatContentWidth(900)}>width</button>
      <button onClick={() => setChatContentWidth(null)}>width reset</button>
      <button onClick={() => setThemeColor("red")}>color</button>
      <button onClick={() => setCustomCssEnabled(true)}>css</button>
      <button onClick={() => setIslandGap("roomy")}>gap</button>
    </>
  )
}

function renderProvider() {
  return render(
    <AppearanceProvider>
      <WidthProbe />
    </AppearanceProvider>
  )
}

async function settle() {
  await act(async () => {
    await vi.runAllTimersAsync()
  })
}

interface MirrorArgs {
  values: Record<string, string>
  changed: string[]
}

function mirrorCalls(): MirrorArgs[] {
  return call.mock.calls
    .filter(([command]) => command === "config_sync_mirror_appearance")
    .map(([, args]) => args as MirrorArgs)
}

function mirrored(): Record<string, string>[] {
  return mirrorCalls().map(({ values }) => values)
}

beforeEach(() => {
  localStorage.clear()
  call.mockClear()
  env.localDesktop = false
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
  document.documentElement.removeAttribute("style")
  document.documentElement.removeAttribute("data-island-gap")
})

describe("appearance mirroring for config sync", () => {
  /// Opening a fresh browser against a codeg-server must not replace the
  /// server's appearance mirror with that browser's near-empty storage: the
  /// mount-time font-stack cache fix is not a user change.
  it("does not mirror when a fresh browser merely opens", async () => {
    renderProvider()
    await settle()
    // The cache fix itself still happened, locally.
    expect(localStorage.getItem(STORAGE_KEY_UI_FONT_STACK)).not.toBeNull()
    expect(mirrored()).toEqual([])
  })

  it("mirrors a local desktop window on launch, cache fix included", async () => {
    env.localDesktop = true
    renderProvider()
    await settle()
    expect(mirrored()).toHaveLength(1)
    expect(mirrored()[0][STORAGE_KEY_UI_FONT_STACK]).toBeDefined()
  })

  it("mirrors a user's change, including the chat width", async () => {
    renderProvider()
    await settle()
    fireEvent.click(screen.getByText("width"))
    await settle()
    expect(mirrored()).toEqual([
      expect.objectContaining({ "codeg-chat-content-width": "900" }),
    ])

    fireEvent.click(screen.getByText("color"))
    await settle()
    expect(mirrored()[1]).toEqual(
      expect.objectContaining({ "codeg-theme-color": "red" })
    )
  })

  it("mirrors the island gap", async () => {
    renderProvider()
    await settle()
    fireEvent.click(screen.getByText("gap"))
    await settle()
    expect(mirrored()).toEqual([
      expect.objectContaining({ "codeg-island-gap": "roomy" }),
    ])
  })
  /// #1566: a phone or browser stores only its own few settings. What it
  /// sends has to name the ones the user changed, or the backend cannot tell
  /// "never set here" from "reset to its default".
  it("names only the settings the user changed", async () => {
    renderProvider()
    await settle()
    fireEvent.click(screen.getByText("css"))
    await settle()
    fireEvent.click(screen.getByText("width"))
    fireEvent.click(screen.getByText("color"))
    await settle()
    fireEvent.click(screen.getByText("width reset"))
    await settle()

    expect(mirrorCalls().map(({ changed }) => changed)).toEqual([
      ["codeg-custom-css-enabled"],
      ["codeg-chat-content-width", "codeg-theme-color"],
      ["codeg-chat-content-width"],
    ])
    expect(mirrored()[2]).not.toHaveProperty("codeg-chat-content-width")
  })
})
