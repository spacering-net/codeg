import type { ComponentProps } from "react"
import { act, cleanup, render } from "@testing-library/react"
import { afterEach, beforeEach, expect, it, vi } from "vitest"

import { AppearanceContext } from "@/components/appearance-provider"
import { IslandSeam } from "./island-seam"

type Context = ComponentProps<typeof AppearanceContext.Provider>["value"]

/** The strip is 1000 wide at x 20, the island below it as wide, its corners
 *  10 px round, a tab's 5 px, its foot 9.6 px. */
const boxes: Record<string, [left: number, width: number]> = {
  strip: [20, 1000],
  island: [20, 1000],
  one: [40, 190],
  two: [230, 190],
}

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    }
  )
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    function (this: HTMLElement) {
      const [left, width] = boxes[this.id] ?? [0, 0]
      const top = this.id === "island" ? 39 : this.id === "strip" ? 0 : 6
      const height = this.className === "browser-tab-seat" ? 9.6 : 34
      return { left, right: left + width, width, top, height } as DOMRect
    }
  )
})

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

function Strip({ active, seam = true }: { active?: string; seam?: boolean }) {
  return (
    <AppearanceContext.Provider value={{ themeIslandSeam: seam } as Context}>
      <div id="strip" className="island-strip">
        {["one", "two"].map((id) => (
          <div
            key={id}
            id={id}
            className="browser-tab-item"
            data-active={id === active}
          >
            <span className="browser-tab-seat" />
            <span
              className="browser-tab-content"
              style={{ borderTopLeftRadius: "5px" }}
            />
          </div>
        ))}
        <IslandSeam />
      </div>
      <div
        id="island"
        className="island-bg"
        style={{ borderTopLeftRadius: "10px" }}
      />
    </AppearanceContext.Provider>
  )
}

const island = () => document.getElementById("island")!
const rim = (name: string) => {
  const el = document.querySelector<HTMLElement>(`[data-island-rim="${name}"]`)!
  return el.hidden ? null : [el.style.left, el.style.width, el.style.top]
}

it("opens the island's outline under the selected tab, feet included", () => {
  render(<Strip active="two" />)
  // The tab from 210 to 400 within the strip, 9.6 px of foot on each side,
  // half a pixel of them over the outline.
  expect(island().style.getPropertyValue("--seam-start")).toBe("200.9px")
  expect(island().style.getPropertyValue("--seam-end")).toBe("409.1px")
  expect(rim("start")).toEqual(["4px", "196.4px", "39px"])
  expect(rim("end")).toEqual(["409.6px", "586.4px", "39px"])
  expect(rim("tab")).toEqual(["212px", "186px", "6px"])
})

it("follows the selection", async () => {
  const { rerender } = render(<Strip active="two" />)
  rerender(<Strip active="one" />)
  await act(async () => {})
  expect(island().style.getPropertyValue("--seam-start")).toBe("10.9px")
  // Hardly any border left of the first tab: nothing lies there.
  expect(rim("start")).toBeNull()
})

it("runs the whole way with no tab selected", () => {
  render(<Strip />)
  expect(island().style.getPropertyValue("--seam-start")).toBe("")
  expect(rim("tab")).toEqual(["4px", "992px", "39px"])
  expect(rim("start")).toBeNull()
  expect(rim("end")).toBeNull()
})

it("is nothing with any other theme, and leaves nothing behind", () => {
  const { rerender } = render(<Strip active="two" />)
  rerender(<Strip active="two" seam={false} />)
  expect(document.querySelector(".island-seam")).toBeNull()
  expect(island().style.getPropertyValue("--seam-start")).toBe("")
})

it("is nothing outside the appearance provider", () => {
  render(<IslandSeam />)
  expect(document.querySelector(".island-seam")).toBeNull()
})
