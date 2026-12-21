import { describe, expect, it } from "vitest"

import { statusBarFitsLabels, watchStatusBarFit } from "./status-bar-layout"

/**
 * jsdom has no layout, so each cluster reports a width by hand: `full` while
 * it is being measured at its natural width (labels shown), `squeezed`
 * otherwise. The bar's room comes from `clientWidth`.
 */
function makeBar(room: number, clusters: { full: number; squeezed: number }[]) {
  const bar = document.createElement("div")
  Object.defineProperty(bar, "clientWidth", { value: room })
  for (const { full, squeezed } of clusters) {
    const el = document.createElement("div")
    el.style.color = "red"
    el.getBoundingClientRect = () =>
      ({
        width: el.style.minWidth === "max-content" ? full : squeezed,
      }) as DOMRect
    bar.appendChild(el)
  }
  document.body.appendChild(bar)
  return bar
}

describe("statusBarFitsLabels", () => {
  it("fits when both clusters at full width and the gap fit the room", () => {
    // 200 + 12 + 200 = 412
    expect(
      statusBarFitsLabels(
        makeBar(412, [
          { full: 200, squeezed: 150 },
          { full: 200, squeezed: 150 },
        ])
      )
    ).toBe(true)
    expect(
      statusBarFitsLabels(
        makeBar(411, [
          { full: 200, squeezed: 150 },
          { full: 200, squeezed: 150 },
        ])
      )
    ).toBe(false)
  })

  it("measures with the labels shown and leaves the bar as it found it", () => {
    const bar = makeBar(100, [{ full: 200, squeezed: 90 }])
    bar.dataset.compact = "true"
    let seen: string | undefined
    const cluster = bar.firstElementChild as HTMLElement
    const measure = cluster.getBoundingClientRect
    cluster.getBoundingClientRect = () => {
      seen = bar.dataset.compact
      return measure()
    }
    expect(statusBarFitsLabels(bar)).toBe(false)
    expect(seen).toBe("false")
    expect(bar.dataset.compact).toBe("true")
    expect(cluster.style.cssText).toBe("color: red;")
  })

  it("counts only the first child of an elastic part", () => {
    const bar = makeBar(300, [{ full: 0, squeezed: 0 }])
    const cluster = bar.firstElementChild as HTMLElement
    const elastic = document.createElement("span")
    elastic.setAttribute("data-status-bar-elastic", "")
    const first = document.createElement("span")
    first.getBoundingClientRect = () => ({ width: 40 }) as DOMRect
    elastic.appendChild(first)
    cluster.appendChild(elastic)
    let cap = ""
    cluster.getBoundingClientRect = () => {
      cap = elastic.style.maxWidth
      return { width: 0 } as DOMRect
    }
    statusBarFitsLabels(bar)
    expect(cap).toBe("40px")
    expect(elastic.style.maxWidth).toBe("")
  })
})

describe("watchStatusBarFit", () => {
  it("marks the bar compact only when its labels do not fit", () => {
    const wide = makeBar(500, [{ full: 200, squeezed: 200 }])
    const stopWide = watchStatusBarFit(wide)
    expect(wide.dataset.compact).toBe("false")
    const narrow = makeBar(100, [{ full: 200, squeezed: 90 }])
    const stopNarrow = watchStatusBarFit(narrow)
    expect(narrow.dataset.compact).toBe("true")
    stopWide?.()
    stopNarrow?.()
  })
})
