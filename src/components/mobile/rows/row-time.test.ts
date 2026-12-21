import { describe, expect, it } from "vitest"

import { formatRowDuration, formatRowTime, rowTimeGroupOf } from "./row-time"

const NOW = new Date(2026, 11, 18, 15, 30).getTime()
const at = (d: number, h: number, m = 0) =>
  new Date(2026, 11, d, h, m).getTime()

describe("formatRowTime", () => {
  it("says minutes within the hour, then the clock today", () => {
    expect(formatRowTime(NOW - 5 * 60_000, NOW, "en")).toBe("5 minutes ago")
    expect(formatRowTime(at(18, 9, 5), NOW, "en")).toBe("09:05 AM")
  })

  it("says yesterday, then the weekday, then the date", () => {
    expect(formatRowTime(at(17, 23), NOW, "en")).toBe("yesterday")
    expect(formatRowTime(at(15, 12), NOW, "en")).toBe("Tue")
    expect(formatRowTime(at(3, 12), NOW, "en")).toBe("12/3")
    expect(formatRowTime(new Date(2025, 0, 2).getTime(), NOW, "en")).toBe(
      "1/2/2025"
    )
  })
})

describe("formatRowDuration", () => {
  it("rounds up to a minute, then whole hours and days", () => {
    expect(formatRowDuration(10_000, "en")).toBe("1 min")
    expect(formatRowDuration(4 * 60_000, "en")).toBe("4 min")
    expect(formatRowDuration(125 * 60_000, "en")).toBe("2 hr")
    expect(formatRowDuration(50 * 3_600_000, "en")).toBe("2 days")
  })
})

describe("rowTimeGroupOf", () => {
  it("counts local calendar days", () => {
    expect(rowTimeGroupOf(at(18, 0, 1), NOW)).toBe("today")
    expect(rowTimeGroupOf(at(17, 23, 59), NOW)).toBe("yesterday")
    expect(rowTimeGroupOf(at(12, 1), NOW)).toBe("previous7Days")
    expect(rowTimeGroupOf(at(1, 1), NOW)).toBe("previous30Days")
    expect(rowTimeGroupOf(at(1, 1) - 40 * 86_400_000, NOW)).toBe("older")
    expect(rowTimeGroupOf(null, NOW)).toBe("older")
  })
})
