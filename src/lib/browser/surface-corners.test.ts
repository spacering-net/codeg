import { afterEach, describe, expect, it, vi } from "vitest"

import {
  isSquare,
  matchIslandCorners,
  measureSurfaceCorners,
  parseCornerRadius,
  sameCorners,
  SQUARE_CORNERS,
} from "./surface-corners"

const ISLAND = { left: 100, top: 40, right: 900, bottom: 640 }
const RADII = { topLeft: 14, topRight: 14, bottomRight: 14, bottomLeft: 14 }

describe("matchIslandCorners", () => {
  // The usual case: a header above the page, the page filling the island
  // from there to its bottom — only the bottom corners are under a curve.
  it("rounds the corners a page shares with its island", () => {
    expect(matchIslandCorners({ ...ISLAND, top: 80 }, ISLAND, RADII)).toEqual({
      topLeft: 0,
      topRight: 0,
      bottomRight: 14,
      bottomLeft: 14,
    })
    // A page that IS the island: every corner.
    expect(matchIslandCorners(ISLAND, ISLAND, RADII)).toEqual(RADII)
  })

  it("takes each corner's own radius", () => {
    expect(
      matchIslandCorners(ISLAND, ISLAND, {
        topLeft: 1,
        topRight: 2,
        bottomRight: 3,
        bottomLeft: 4,
      })
    ).toEqual({ topLeft: 1, topRight: 2, bottomRight: 3, bottomLeft: 4 })
  })

  // Layout lands on fractions of a pixel; a page a pixel inside its island's
  // edge is still under the curve.
  it("matches an edge within a pixel and no further", () => {
    const within = { left: 100.8, top: 80, right: 899.2, bottom: 639 }
    expect(matchIslandCorners(within, ISLAND, RADII)).toEqual({
      topLeft: 0,
      topRight: 0,
      bottomRight: 14,
      bottomLeft: 14,
    })
    const beyond = { left: 101.5, top: 80, right: 900, bottom: 640 }
    expect(matchIslandCorners(beyond, ISLAND, RADII)).toEqual({
      topLeft: 0,
      topRight: 0,
      bottomRight: 14,
      bottomLeft: 0,
    })
  })

  // A page beside a sidebar inside the island, or above a status strip: the
  // island's fill covers the corner it does not reach.
  it("leaves corners away from the island's square", () => {
    expect(
      matchIslandCorners(
        { left: 300, top: 80, right: 900, bottom: 600 },
        ISLAND,
        RADII
      )
    ).toEqual(SQUARE_CORNERS)
  })
})

describe("parseCornerRadius", () => {
  it("reads computed px, percentages and elliptical pairs", () => {
    expect(parseCornerRadius("14px", 800, 600)).toBe(14)
    expect(parseCornerRadius("22.4px", 800, 600)).toBe(22.4)
    expect(parseCornerRadius("0px", 800, 600)).toBe(0)
    // Horizontal against the width, vertical against the height; the curve
    // to stay inside of is the smaller.
    expect(parseCornerRadius("10%", 800, 600)).toBe(60)
    expect(parseCornerRadius("20px 12px", 800, 600)).toBe(12)
  })

  it("reads anything else as square", () => {
    expect(parseCornerRadius("", 800, 600)).toBe(0)
    expect(parseCornerRadius("auto", 800, 600)).toBe(0)
    expect(parseCornerRadius("-4px", 800, 600)).toBe(0)
  })
})

describe("isSquare / sameCorners", () => {
  it("compares to half a pixel and treats missing radii as square", () => {
    expect(isSquare(SQUARE_CORNERS)).toBe(true)
    expect(isSquare({ ...SQUARE_CORNERS, bottomLeft: 14 })).toBe(false)
    expect(sameCorners(undefined, SQUARE_CORNERS)).toBe(true)
    expect(sameCorners(RADII, { ...RADII, topLeft: 14.2 })).toBe(true)
    expect(sameCorners(RADII, { ...RADII, topLeft: 16 })).toBe(false)
    expect(sameCorners(undefined, RADII)).toBe(false)
  })
})

describe("measureSurfaceCorners", () => {
  afterEach(() => {
    vi.restoreAllMocks()
    document.body.innerHTML = ""
  })

  function rect(edges: typeof ISLAND): DOMRect {
    return {
      ...edges,
      x: edges.left,
      y: edges.top,
      width: edges.right - edges.left,
      height: edges.bottom - edges.top,
      toJSON: () => ({}),
    }
  }

  function islandStyle(
    radius: string,
    border = "0px"
  ): Partial<CSSStyleDeclaration> {
    return {
      borderTopLeftRadius: radius,
      borderTopRightRadius: radius,
      borderBottomRightRadius: radius,
      borderBottomLeftRadius: radius,
      borderLeftWidth: border,
      borderTopWidth: border,
      borderRightWidth: border,
      borderBottomWidth: border,
    }
  }

  function mount(style: Partial<CSSStyleDeclaration>) {
    const island = document.createElement("div")
    island.setAttribute("data-island", "")
    const column = document.createElement("div")
    const surface = document.createElement("div")
    column.appendChild(surface)
    island.appendChild(column)
    document.body.appendChild(island)
    vi.spyOn(island, "getBoundingClientRect").mockReturnValue(rect(ISLAND))
    const real = window.getComputedStyle.bind(window)
    vi.spyOn(window, "getComputedStyle").mockImplementation((el, pseudo) =>
      el === island ? (style as CSSStyleDeclaration) : real(el, pseudo)
    )
    return surface
  }

  it("matches the surface against the island around it", () => {
    const surface = mount(islandStyle("14px"))
    expect(measureSurfaceCorners(surface, { ...ISLAND, top: 80 })).toEqual({
      topLeft: 0,
      topRight: 0,
      bottomRight: 14,
      bottomLeft: 14,
    })
  })

  // A bordered island's content meets the inner curve, inside the border.
  it("measures inside the island's border", () => {
    const surface = mount(islandStyle("14px", "2px"))
    expect(
      measureSurfaceCorners(surface, {
        left: 102,
        top: 80,
        right: 898,
        bottom: 638,
      })
    ).toEqual({ topLeft: 0, topRight: 0, bottomRight: 12, bottomLeft: 12 })
  })

  it("is square outside any island", () => {
    const surface = document.createElement("div")
    document.body.appendChild(surface)
    expect(measureSurfaceCorners(surface, ISLAND)).toEqual(SQUARE_CORNERS)
  })
})
