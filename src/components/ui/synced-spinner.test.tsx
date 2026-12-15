import { render } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { SyncedSpinner } from "./synced-spinner"

describe("SyncedSpinner", () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it("rotates an HTML span wrapper instead of the SVG icon", () => {
    const { container } = render(<SyncedSpinner small className="size-3.5" />)
    const root = container.querySelector(
      '[data-slot="synced-spinner"]'
    ) as HTMLElement | null
    expect(root?.tagName).toBe("SPAN")
    expect(root).toHaveClass("motion-spin-small", "size-3.5")
    const svg = root?.querySelector("svg")
    expect(svg).not.toBeNull()
    expect(svg).toHaveClass("size-full")
    expect(container.querySelector("svg.motion-spin-small")).toBeNull()
    expect(container.querySelector("svg.motion-spin")).toBeNull()
  })

  it("leaves the SVG unsized when no explicit size class is passed (so Button rules size it)", () => {
    const { container } = render(<SyncedSpinner small />)
    const svg = container.querySelector("svg")
    expect(svg).not.toBeNull()
    expect(svg?.getAttribute("class") ?? "").not.toMatch(/\bsize-/)
  })

  it("does not read max-w / min-h or a descendant-aimed size as the spinner's own size", () => {
    for (const className of ["max-w-4", "min-h-4", "[&_svg]:size-4"]) {
      const { container, unmount } = render(
        <SyncedSpinner className={className} />
      )
      expect(container.querySelector("svg")).not.toHaveClass("size-full")
      unmount()
    }
    const { container } = render(<SyncedSpinner className="sm:size-4" />)
    expect(container.querySelector("svg")).toHaveClass("size-full")
  })

  it("re-stamps animationDelay on OverlayHostHiddenProvider hidden -> visible transition", () => {
    const nowSpy = vi.spyOn(Date, "now").mockReturnValue(1_200_100)
    const { container, rerender } = render(
      <OverlayHostHiddenProvider hidden={false}>
        <SyncedSpinner />
      </OverlayHostHiddenProvider>
    )
    const spinner = container.querySelector(
      '[data-slot="synced-spinner"]'
    ) as HTMLElement
    expect(spinner.style.animationDelay).toBe("-100ms")

    // Visible re-render does not disturb the running animation's phase.
    nowSpy.mockReturnValue(1_200_450)
    rerender(
      <OverlayHostHiddenProvider hidden={false}>
        <SyncedSpinner />
      </OverlayHostHiddenProvider>
    )
    expect(spinner.style.animationDelay).toBe("-100ms")

    // Hide, advance clock, then reveal: delay re-stamps to the new shared phase.
    rerender(
      <OverlayHostHiddenProvider hidden={true}>
        <SyncedSpinner />
      </OverlayHostHiddenProvider>
    )
    nowSpy.mockReturnValue(1_200_825)
    rerender(
      <OverlayHostHiddenProvider hidden={false}>
        <SyncedSpinner />
      </OverlayHostHiddenProvider>
    )
    expect(spinner.style.animationDelay).toBe("-825ms")
  })
})
