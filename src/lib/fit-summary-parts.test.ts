import { describe, expect, it } from "vitest"

import { fitSummaryParts, type FitPart } from "./fit-summary-parts"

// Display order: model / effort / mode / other; priority model > mode >
// effort > other > switch.
const parts: FitPart[] = [
  { key: "model", width: 80, priority: 0 },
  { key: "effort", width: 40, priority: 2 },
  { key: "mode", width: 50, priority: 1 },
  { key: "other", width: 30, priority: 3 },
  { key: "fast", width: 30, priority: 4 },
]
const opts = { separator: 10, minTruncated: 48 }

describe("fitSummaryParts", () => {
  it("keeps every value when there is room, in display order", () => {
    expect(fitSummaryParts(parts, 1000, opts)).toEqual({
      keys: ["model", "effort", "mode", "other", "fast"],
      truncated: null,
    })
  })

  it("drops by priority, not by position", () => {
    // model 80 + 10 + mode 50 = 140; + 10 + effort 40 = 190.
    expect(fitSummaryParts(parts, 140, opts).keys).toEqual(["model", "mode"])
    expect(fitSummaryParts(parts, 189, opts).keys).toEqual(["model", "mode"])
    expect(fitSummaryParts(parts, 190, opts).keys).toEqual([
      "model",
      "effort",
      "mode",
    ])
  })

  it("never shows a lower value while a higher one is hidden", () => {
    // After model (80) and mode (140), effort (40) does not fit in 175, but
    // `other` (30) would — it still stays out.
    expect(fitSummaryParts(parts, 175, opts).keys).toEqual(["model", "mode"])
  })

  it("shows the model alone when only it fits", () => {
    expect(fitSummaryParts(parts, 100, opts)).toEqual({
      keys: ["model"],
      truncated: null,
    })
  })

  it("cuts the model short when even it does not fit", () => {
    expect(fitSummaryParts(parts, 60, opts)).toEqual({
      keys: ["model"],
      truncated: "model",
    })
  })

  it("leaves only the icon when not even a cut-short model fits", () => {
    expect(fitSummaryParts(parts, 47, opts)).toEqual({
      keys: [],
      truncated: null,
    })
  })

  it("keeps the order of equal priorities", () => {
    const same: FitPart[] = [
      { key: "a", width: 10, priority: 3 },
      { key: "b", width: 10, priority: 3 },
    ]
    expect(fitSummaryParts(same, 25, opts).keys).toEqual(["a"])
  })

  it("is empty for no values", () => {
    expect(fitSummaryParts([], 100, opts)).toEqual({
      keys: [],
      truncated: null,
    })
  })
})
