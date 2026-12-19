// Which corners of a native surface have to be rounded, and by how much.
//
// The workspace's panels are islands (`components/layout/island.tsx`):
// rounded rectangles that clip their DOM to those corners. A browser page (or
// a document guest) is a native view painted OVER its placeholder, which no
// CSS can clip — so where the placeholder reaches an island's rounded corner,
// the page's square corner would poke out of it. The backend rounds the
// corners it is told about; this works out which ones those are.

import type { CornerRadii } from "./types"

export const SQUARE_CORNERS: CornerRadii = {
  topLeft: 0,
  topRight: 0,
  bottomRight: 0,
  bottomLeft: 0,
}

/** How far apart (CSS px) two edges may be and still be the same edge:
 *  layout lands on fractional pixels, and a page one pixel inside the island's
 *  edge is still under its curve. */
export const CORNER_TOLERANCE_PX = 1

/** A rectangle by its edges, as `getBoundingClientRect()` gives them. */
export interface Edges {
  left: number
  top: number
  right: number
  bottom: number
}

/**
 * The radii a surface at `surface` needs inside an island whose inner edges
 * are `island` and whose corners are `islandRadii`: an island corner's radius
 * for each surface corner that sits on that same corner (both of its edges
 * within `tolerance`), 0 for every other — a corner away from the island's is
 * covered by the island's own fill around it, and needs nothing.
 */
export function matchIslandCorners(
  surface: Edges,
  island: Edges,
  islandRadii: CornerRadii,
  tolerance: number = CORNER_TOLERANCE_PX
): CornerRadii {
  const near = (a: number, b: number) => Math.abs(a - b) <= tolerance
  const left = near(surface.left, island.left)
  const right = near(surface.right, island.right)
  const top = near(surface.top, island.top)
  const bottom = near(surface.bottom, island.bottom)
  return {
    topLeft: top && left ? islandRadii.topLeft : 0,
    topRight: top && right ? islandRadii.topRight : 0,
    bottomRight: bottom && right ? islandRadii.bottomRight : 0,
    bottomLeft: bottom && left ? islandRadii.bottomLeft : 0,
  }
}

/**
 * A computed `border-*-radius` in px for a box `width` × `height`. Computed
 * values are px or a percentage, one value (circular) or two (horizontal and
 * vertical); an elliptical corner is taken at its smaller radius, which is
 * the curve the surface must stay inside of. Anything unreadable is 0.
 */
export function parseCornerRadius(
  value: string,
  width: number,
  height: number
): number {
  const parts = value.trim().split(/\s+/).filter(Boolean)
  if (parts.length === 0) return 0
  const resolve = (part: string, side: number) => {
    const n = Number.parseFloat(part)
    if (!Number.isFinite(n) || n <= 0) return 0
    return part.endsWith("%") ? (n / 100) * side : n
  }
  const horizontal = resolve(parts[0], width)
  const vertical = resolve(parts[1] ?? parts[0], height)
  return Math.min(horizontal, vertical)
}

export function isSquare(radii: CornerRadii): boolean {
  return (
    radii.topLeft <= 0 &&
    radii.topRight <= 0 &&
    radii.bottomRight <= 0 &&
    radii.bottomLeft <= 0
  )
}

function px(value: string): number {
  const n = Number.parseFloat(value)
  return Number.isFinite(n) ? n : 0
}

/**
 * The corner radii the surface on `el`, at `rect`, needs: matched against the
 * closest island around it, inside that island's border (whose inner curve is
 * the outer radius less the border's width). Square outside any island.
 */
export function measureSurfaceCorners(el: Element, rect: Edges): CornerRadii {
  const island = el.parentElement?.closest("[data-island]")
  const view = island?.ownerDocument.defaultView
  if (!island || !view) return SQUARE_CORNERS
  const style = view.getComputedStyle(island)
  const box = island.getBoundingClientRect()
  const borderLeft = px(style.borderLeftWidth)
  const borderTop = px(style.borderTopWidth)
  const borderRight = px(style.borderRightWidth)
  const borderBottom = px(style.borderBottomWidth)
  const radius = (value: string, a: number, b: number) =>
    Math.max(
      0,
      parseCornerRadius(value, box.width, box.height) - Math.max(a, b)
    )
  return matchIslandCorners(
    rect,
    {
      left: box.left + borderLeft,
      top: box.top + borderTop,
      right: box.right - borderRight,
      bottom: box.bottom - borderBottom,
    },
    {
      topLeft: radius(style.borderTopLeftRadius, borderTop, borderLeft),
      topRight: radius(style.borderTopRightRadius, borderTop, borderRight),
      bottomRight: radius(
        style.borderBottomRightRadius,
        borderBottom,
        borderRight
      ),
      bottomLeft: radius(
        style.borderBottomLeftRadius,
        borderBottom,
        borderLeft
      ),
    }
  )
}

/** Whether two sets of radii differ by less than half a pixel everywhere. */
export function sameCorners(
  a: CornerRadii | undefined,
  b: CornerRadii | undefined
): boolean {
  const x = a ?? SQUARE_CORNERS
  const y = b ?? SQUARE_CORNERS
  return (
    Math.abs(x.topLeft - y.topLeft) < 0.5 &&
    Math.abs(x.topRight - y.topRight) < 0.5 &&
    Math.abs(x.bottomRight - y.bottomRight) < 0.5 &&
    Math.abs(x.bottomLeft - y.bottomLeft) < 0.5
  )
}
