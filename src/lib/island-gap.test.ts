import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"

import { ISLAND_GAP_REM, islandGapPx } from "./island-gap"

const globalsCss = readFileSync(
  resolve(process.cwd(), "src/app/globals.css"),
  "utf8"
).replace(/\/\*[\s\S]*?\*\//g, "")

/** The `--island-gap` declared by the rule with exactly this selector. */
function islandGapIn(selector: string): string | undefined {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
  // Lookbehind, not a consumed `}`: adjacent rules each still match.
  const rule = new RegExp(`(?<=^|\\})\\s*${escaped}\\s*\\{([^}]*)\\}`, "g")
  for (const [, body] of globalsCss.matchAll(rule)) {
    const gap = /--island-gap:\s*([^;]+);/.exec(body)
    if (gap) return gap[1].trim()
  }
  return undefined
}

// The layout's pixel math (panels share the width the gaps leave them) uses
// ISLAND_GAP_REM, while the gaps themselves are drawn from globals.css. The
// two must name the same sizes, or the panels come out a few pixels off.
describe("ISLAND_GAP_REM", () => {
  it("matches the compact --island-gap in globals.css", () => {
    expect(islandGapIn(":root")).toBe(`${ISLAND_GAP_REM.compact}rem`)
  })

  it("matches the roomy --island-gap in globals.css", () => {
    expect(islandGapIn(':root[data-island-gap="roomy"]')).toBe(
      `${ISLAND_GAP_REM.roomy}rem`
    )
  })

  it("converts to px at the app zoom", () => {
    expect(islandGapPx("compact")).toBe(6)
    expect(islandGapPx("roomy", 200)).toBe(20)
  })
})
