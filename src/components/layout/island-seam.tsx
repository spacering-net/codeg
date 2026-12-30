"use client"

import { useContext, useLayoutEffect, useRef } from "react"

import { AppearanceContext } from "@/components/appearance-provider"

/** The three stretches of border something can lie on. */
const RIMS = ["start", "end", "tab"] as const

/**
 * Joins the selected tab and the island below it into one outline, for a
 * theme that draws the islands' edge itself (`decor.parts.island`). Such an
 * island may be see-through, so the tab can't simply cover the edge under it,
 * as it does otherwise (globals.css, `.island-strip`).
 *
 * Rendered as a child of the `island-strip`. It measures where the selected
 * tab stands and
 * - leaves that stretch out of the island's outline (`--seam-start/end` on the
 *   island, globals.css);
 * - lays the theme's cap (snow, say) on the border to the left and right of
 *   the tab, and on top of the tab.
 *
 * Nothing at all with any other theme.
 */
export function IslandSeam() {
  const on = useContext(AppearanceContext)?.themeIslandSeam ?? false
  return on ? <Seam /> : null
}

function Seam() {
  const ref = useRef<HTMLSpanElement | null>(null)

  useLayoutEffect(() => {
    const seam = ref.current
    const strip = seam?.parentElement
    if (!seam || !strip) return
    const rims = Object.fromEntries(
      RIMS.map((name) => [
        name,
        seam.querySelector<HTMLElement>(`[data-island-rim="${name}"]`),
      ])
    )
    let island: HTMLElement | null = null
    let tab: HTMLElement | null = null

    const place = (name: string, left: number, right: number, top: number) => {
      const rim = rims[name]
      if (!rim) return
      // Shorter than this it would only be two ends pushed together.
      const shown = right - left >= 16
      rim.hidden = !shown
      if (!shown) return
      rim.style.left = `${left}px`
      rim.style.width = `${right - left}px`
      rim.style.top = `${top}px`
    }

    const measure = () => {
      const next = findIsland(strip)
      const nextTab = strip.querySelector<HTMLElement>(
        '.browser-tab-item[data-active="true"]'
      )
      if (next !== island) {
        clearSeam(island)
        if (island) sizes.unobserve(island)
        if (next) sizes.observe(next)
        island = next
      }
      if (nextTab !== tab) {
        if (tab) sizes.unobserve(tab)
        if (nextTab) sizes.observe(nextTab)
        tab = nextTab
      }
      const from = strip.getBoundingClientRect()
      const box = island?.getBoundingClientRect()
      if (!island || !box || box.width === 0 || from.width === 0) {
        for (const name of RIMS) place(name, 0, 0, 0)
        clearSeam(island)
        return
      }
      const left = box.left - from.left
      const right = box.right - from.left
      const top = box.top - from.top
      const corner = cornerInset(island)
      const at = tab?.getBoundingClientRect()
      if (!tab || !at || at.width === 0) {
        // The whole border, corner to corner, as on top of a tab.
        place("tab", left + corner, right - corner, top)
        place("start", 0, 0, 0)
        place("end", 0, 0, 0)
        clearSeam(island)
        return
      }
      const seat = tab.querySelector<HTMLElement>(".browser-tab-seat")
      // Not `offsetHeight`: that is rounded, and leaves a nick in the outline.
      const foot = seat?.getBoundingClientRect().height ?? 0
      const face = tab.querySelector<HTMLElement>(".browser-tab-content")
      const round = face ? cornerInset(face) : 0
      const start = at.left - from.left
      const end = at.right - from.left
      place("start", left + corner, start - foot, top)
      place("end", end + foot, right - corner, top)
      place("tab", start + round, end - round, at.top - from.top)
      // Half a pixel under the feet's arcs, so the two lines always meet.
      setSeam(island, start - foot - left + 0.5, end + foot - left - 0.5)
    }

    const sizes = new ResizeObserver(measure)
    sizes.observe(strip)
    // Another tab selected, closed, renamed or dragged.
    const changes = new MutationObserver((records) => {
      if (records.some(({ target }) => !seam.contains(target))) measure()
    })
    changes.observe(strip, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["data-active", "style", "class"],
    })
    measure()
    return () => {
      sizes.disconnect()
      changes.disconnect()
      clearSeam(island)
    }
  }, [])

  return (
    <span ref={ref} aria-hidden className="island-seam">
      {RIMS.map((name) => (
        <span key={name} data-island-rim={name} hidden />
      ))}
    </span>
  )
}

/** How far in from a round corner the cap's drooping end meets the curve. */
function cornerInset(box: HTMLElement): number {
  return parseFloat(getComputedStyle(box).borderTopLeftRadius) * 0.4 || 0
}

/** The island right below the strip, itself or its top half. */
function findIsland(strip: HTMLElement): HTMLElement | null {
  const below = strip.nextElementSibling
  return below instanceof HTMLElement && below.classList.contains("island-bg")
    ? below
    : null
}

function setSeam(island: HTMLElement, start: number, end: number) {
  island.style.setProperty("--seam-start", `${start}px`)
  island.style.setProperty("--seam-end", `${end}px`)
}

function clearSeam(island: HTMLElement | null) {
  island?.style.removeProperty("--seam-start")
  island?.style.removeProperty("--seam-end")
}
