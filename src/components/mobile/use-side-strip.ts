"use client"

import { useLayoutEffect, useState } from "react"

/** The side of the screen the strip is on — left or right as held, whichever
 *  way the language runs. */
export type SideStrip = "left" | "right"

/** The narrowest safe area the tabs fit in. A phone's notch in landscape
 *  takes about 60px, an Android phone's side buttons 48px. */
export const SIDE_STRIP_MIN_WIDTH = 72

/** Which side alone has a safe area wide enough for the tabs. */
export function sideStripOf(left: number, right: number): SideStrip | null {
  const onLeft = left >= SIDE_STRIP_MIN_WIDTH
  const onRight = right >= SIDE_STRIP_MIN_WIDTH
  if (onLeft === onRight) return null
  return onLeft ? "left" : "right"
}

/**
 * The strip a phone keeps down one side of the screen for its status bar (an
 * iPhone Duo): the system draws in the top of it only, so the shell stands
 * its tabs in the rest. `null` everywhere else — a notch in landscape clears
 * both sides, and by less.
 *
 * Measured on two unseen boxes as wide as `--safe-left` and `--safe-right`
 * (`env()` has no value a script can read): two, since a phone turned upside
 * down moves the strip across without changing the width between them.
 */
export function useSideStrip(): SideStrip | null {
  const [strip, setStrip] = useState<SideStrip | null>(null)
  // Before paint, so the tabs do not start out along the bottom.
  useLayoutEffect(() => {
    const probes = (["left", "right"] as const).map((side) => {
      const probe = document.createElement("div")
      probe.dataset.safeSide = side
      probe.setAttribute("aria-hidden", "true")
      probe.style.cssText = `position:fixed;top:0;left:0;height:0;width:var(--safe-${side});visibility:hidden;pointer-events:none`
      document.body.appendChild(probe)
      return probe
    })
    const measure = () =>
      setStrip(sideStripOf(probes[0].offsetWidth, probes[1].offsetWidth))
    measure()
    const observer = new ResizeObserver(measure)
    probes.forEach((probe) => observer.observe(probe))
    return () => {
      observer.disconnect()
      probes.forEach((probe) => probe.remove())
    }
  }, [])
  return strip
}
