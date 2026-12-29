import { act, renderHook, waitFor } from "@testing-library/react"
import type { ReactNode } from "react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { AppearanceContext } from "@/components/appearance-provider"
import {
  FRAME_THEME_SETTLE_MS,
  readFrameTheme,
  sameFrameTheme,
  useFrameTheme,
  withFrameLaunch,
} from "@/components/extensions/frame/frame-context"
import { clearFrameFonts } from "@/components/extensions/frame/frame-font"
import type { ThemeDecor } from "@/lib/theme-decor"

const root = document.documentElement

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  clearFrameFonts()
  Reflect.deleteProperty(document, "styleSheets")
  root.removeAttribute("style")
  root.removeAttribute("data-workspace-bg")
  root.removeAttribute("data-theme-scene")
  root.classList.remove("dark")
})

describe("readFrameTheme", () => {
  it("passes the interface font", () => {
    root.style.setProperty("--font-sans", '"Inter", sans-serif')
    expect(readFrameTheme(root).variables["--font-sans"]).toBe(
      '"Inter", sans-serif'
    )
  })

  it("passes the panels' opacity only while a workspace background is on", () => {
    root.style.setProperty("--ws-surface-alpha", "0.6")
    expect(readFrameTheme(root).variables).not.toHaveProperty(
      "--ws-surface-alpha"
    )

    root.setAttribute("data-workspace-bg", "on")
    expect(readFrameTheme(root).variables["--ws-surface-alpha"]).toBe("0.6")

    root.setAttribute("data-workspace-bg", "off")
    expect(readFrameTheme(root).variables).not.toHaveProperty(
      "--ws-surface-alpha"
    )
  })
})

describe("readFrameTheme over a theme's scene", () => {
  it("passes the panels' opacity there, not the user's for an image", () => {
    root.style.setProperty("--ws-surface-alpha", "0.3")
    root.style.setProperty("--theme-scene-surface-alpha", "0.72")
    root.setAttribute("data-workspace-bg", "on")
    root.setAttribute("data-theme-scene", "")
    expect(readFrameTheme(root).variables["--ws-surface-alpha"]).toBe("0.72")
  })
})

describe("sameFrameTheme", () => {
  it("tells themes apart by zoom", () => {
    const light = { mode: "light" as const, variables: { "--a": "1" } }
    expect(sameFrameTheme(light, { ...light })).toBe(true)
    expect(sameFrameTheme(light, { ...light, zoom: 100 })).toBe(false)
    const zoomed = { ...light, zoom: 125 }
    expect(sameFrameTheme(zoomed, { ...light, zoom: 125 })).toBe(true)
    expect(sameFrameTheme(zoomed, { ...light, zoom: 150 })).toBe(false)
  })

  it("tells themes apart by decor", () => {
    const light = { mode: "light" as const, variables: {} }
    const iced = { ...light, decor: ":root{}" }
    expect(sameFrameTheme(light, iced)).toBe(false)
    expect(sameFrameTheme(iced, { ...iced })).toBe(true)
  })

  it("tells themes apart by font", () => {
    const light = { mode: "light" as const, variables: {} }
    const inter = { family: "Inter Variable", data: "data:font/woff2;base64,A" }
    expect(sameFrameTheme(light, { ...light, font: inter })).toBe(false)
    expect(
      sameFrameTheme(
        { ...light, font: inter },
        { ...light, font: { ...inter } }
      )
    ).toBe(true)
    expect(
      sameFrameTheme(
        { ...light, font: inter },
        { ...light, font: { ...inter, family: "Geist Variable" } }
      )
    ).toBe(false)
    expect(
      sameFrameTheme(
        { ...light, font: inter },
        { ...light, font: { ...inter, data: "data:font/woff2;base64,B" } }
      )
    ).toBe(false)
  })
})

describe("useFrameTheme", () => {
  const glow = (color: string): ThemeDecor => {
    const parts = { button: { shadow: [{ color, blur: 8 }] } }
    return { light: { parts }, dark: { parts } }
  }
  const withDecor = (themeDecor: ThemeDecor | undefined) =>
    ({ zoomLevel: 100, themeDecor }) as never

  function withZoom(zoomLevel: number) {
    return function Wrapper({ children }: { children: ReactNode }) {
      return (
        <AppearanceContext.Provider value={{ zoomLevel } as never}>
          {children}
        </AppearanceContext.Provider>
      )
    }
  }

  it("carries AppearanceProvider's zoom, and none outside it", () => {
    const outside = renderHook(() => useFrameTheme())
    expect(outside.result.current).not.toHaveProperty("zoom")
    const inside = renderHook(() => useFrameTheme(), {
      wrapper: withZoom(125),
    })
    expect(inside.result.current.zoom).toBe(125)
  })

  it("follows the workspace background switching on", async () => {
    vi.useFakeTimers()
    root.style.setProperty("--ws-surface-alpha", "0.6")
    const { result } = renderHook(() => useFrameTheme())
    expect(result.current.variables).not.toHaveProperty("--ws-surface-alpha")

    await act(async () => {
      root.setAttribute("data-workspace-bg", "on")
      await Promise.resolve()
    })
    expect(result.current.variables).not.toHaveProperty("--ws-surface-alpha")
    // Once the theme settled.
    await act(async () => {
      vi.advanceTimersByTime(FRAME_THEME_SETTLE_MS)
    })
    expect(result.current.variables["--ws-surface-alpha"]).toBe("0.6")
  })

  it("carries the theme's looks for components, settled with its colors", async () => {
    vi.useFakeTimers()
    let value = withDecor(glow("#abc"))
    const { result, rerender } = renderHook(() => useFrameTheme(), {
      wrapper: ({ children }: { children: ReactNode }) => (
        <AppearanceContext.Provider value={value}>
          {children}
        </AppearanceContext.Provider>
      ),
    })
    expect(result.current.decor).toContain("#abc")
    const first = result.current

    // Another theme: its decor comes at once, its colors a moment later.
    value = withDecor(glow("#def"))
    rerender()
    await act(async () => {
      root.style.setProperty("--background", "oklch(0 0 0)")
      await Promise.resolve()
    })
    expect(result.current).toBe(first)
    await act(async () => {
      vi.advanceTimersByTime(FRAME_THEME_SETTLE_MS)
    })
    expect(result.current.decor).toContain("#def")
    expect(result.current.variables["--background"]).toBe("oklch(0 0 0)")

    value = withDecor(undefined)
    rerender()
    await act(async () => {
      vi.advanceTimersByTime(FRAME_THEME_SETTLE_MS)
    })
    expect(result.current).not.toHaveProperty("decor")
  })

  it("adds the bundled interface font's file once it is read", async () => {
    const latin = {
      type: 5,
      style: {
        getPropertyValue: (name: string) =>
          ({
            "font-family": '"Inter Variable"',
            "font-style": "normal",
            src: 'url("/_next/static/media/inter-latin.woff2") format("woff2-variations")',
            "unicode-range": "U+0-FF, U+131",
          })[name] ?? "",
      },
    }
    Object.defineProperty(document, "styleSheets", {
      configurable: true,
      get: () => [{ href: null, cssRules: [latin] }],
    })
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(new Uint8Array([0x77, 0x4f, 0x46, 0x32, 65, 65]))
      )
    )
    root.style.setProperty("--font-sans", '"Inter Variable", sans-serif')
    const { result } = renderHook(() => useFrameTheme())
    expect(result.current).not.toHaveProperty("font")
    await waitFor(() =>
      expect(result.current.font).toEqual({
        family: "Inter Variable",
        data: "data:font/woff2;base64,d09GMkFB",
      })
    )
  })
})

describe("withFrameLaunch", () => {
  it("adds the launch when there is one", () => {
    const context = {
      theme: { mode: "light" as const, variables: {} },
      locale: "en",
    }
    expect(withFrameLaunch(context, null)).toBe(context)
    expect(withFrameLaunch(context, { id: "l-1", data: { a: 1 } })).toEqual({
      ...context,
      launch: { id: "l-1", data: { a: 1 } },
    })
  })
})
