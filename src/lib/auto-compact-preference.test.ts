import { afterEach, beforeEach, describe, expect, it } from "vitest"

import {
  AUTO_COMPACT_DEFAULT_PERCENT,
  AUTO_COMPACT_MAX_PERCENT,
  AUTO_COMPACT_MIN_PERCENT,
} from "@/lib/constants"
import {
  clampAutoCompactPercent,
  getAutoCompactPercent,
  setAutoCompactPercent,
} from "./auto-compact-preference"

describe("auto-compact preference", () => {
  beforeEach(() => {
    window.localStorage.clear()
  })

  afterEach(() => {
    window.localStorage.clear()
  })

  it("defaults every conversation to the product default", () => {
    expect(getAutoCompactPercent(1)).toBe(AUTO_COMPACT_DEFAULT_PERCENT)
    expect(getAutoCompactPercent(null)).toBe(AUTO_COMPACT_DEFAULT_PERCENT)
  })

  it("keeps a separate percentage per conversation", () => {
    setAutoCompactPercent(1, 40)
    setAutoCompactPercent(2, 80)
    expect(getAutoCompactPercent(1)).toBe(40)
    expect(getAutoCompactPercent(2)).toBe(80)
  })

  it("clamps to a usable range and ignores garbage", () => {
    expect(clampAutoCompactPercent(0)).toBe(AUTO_COMPACT_MIN_PERCENT)
    expect(clampAutoCompactPercent(100)).toBe(AUTO_COMPACT_MAX_PERCENT)
    setAutoCompactPercent(1, Number.NaN)
    expect(getAutoCompactPercent(1)).toBe(AUTO_COMPACT_DEFAULT_PERCENT)
    window.localStorage.setItem("codeg:auto-compact-percent:v1:3", "abc")
    expect(getAutoCompactPercent(3)).toBe(AUTO_COMPACT_DEFAULT_PERCENT)
  })

  it("does not persist a conversation-less surface", () => {
    setAutoCompactPercent(null, 30)
    expect(window.localStorage.length).toBe(0)
  })
})
