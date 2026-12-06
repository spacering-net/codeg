import { describe, expect, it } from "vitest"

import { decideBrowserSurface } from "@/hooks/use-browser-surface"

const base = {
  available: true,
  conversations: true,
  workspaceTab: true,
  drawer: false,
}

describe("deciding where a page goes", () => {
  it("uses the file column on the conversations route", () => {
    expect(decideBrowserSurface(base)).toBe("tab")
  })

  it("uses the transcript drawer on a full-page route, never the hidden column", () => {
    // The assistant page paints over the file column: a tab there opens
    // somewhere the person cannot see, so the drawer wins.
    expect(
      decideBrowserSurface({ ...base, conversations: false, drawer: true })
    ).toBe("drawer")
  })

  it("refuses rather than opening off screen when nothing can show a page", () => {
    expect(decideBrowserSurface({ ...base, available: false })).toBeNull()
    expect(
      decideBrowserSurface({ ...base, workspaceTab: false, drawer: false })
    ).toBeNull()
  })

  it("still takes the file column when there is no drawer to prefer", () => {
    // `openPage` returns to the conversations route first, so the column is on
    // screen by the time the tab lands — the fallback is a detour, not a bug.
    expect(
      decideBrowserSurface({ ...base, conversations: false, drawer: false })
    ).toBe("tab")
  })

  it("honours a caller that insists on one placement", () => {
    expect(
      decideBrowserSurface({
        ...base,
        conversations: false,
        drawer: true,
        prefer: "tab",
      })
    ).toBe("tab")
    expect(
      decideBrowserSurface({ ...base, drawer: true, prefer: "drawer" })
    ).toBe("drawer")
    // ...but not one this surface does not have.
    expect(
      decideBrowserSurface({
        ...base,
        conversations: false,
        drawer: false,
        prefer: "drawer",
      })
    ).toBeNull()
  })

  it("falls back to the drawer when the workspace itself is absent", () => {
    // A window with no workbench (pet panel, standalone commit window) can
    // still host a transcript drawer.
    expect(
      decideBrowserSurface({
        ...base,
        conversations: false,
        workspaceTab: false,
        drawer: true,
      })
    ).toBe("drawer")
  })
})
