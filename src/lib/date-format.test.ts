import { describe, expect, it } from "vitest"

import { dateFormat, formatDate } from "./date-format"

describe("formatDate", () => {
  const at = new Date(2026, 10, 5, 14, 32)

  it("writes what toLocale*String writes for the same fields", () => {
    for (const locale of ["en", "zh-CN", "ar"]) {
      expect(
        formatDate(at, locale, { hour: "2-digit", minute: "2-digit" })
      ).toBe(
        at.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" })
      )
      expect(formatDate(at, locale, { weekday: "short" })).toBe(
        at.toLocaleDateString(locale, { weekday: "short" })
      )
      expect(
        formatDate(at, locale, { dateStyle: "medium", timeStyle: "short" })
      ).toBe(
        at.toLocaleString(locale, { dateStyle: "medium", timeStyle: "short" })
      )
    }
  })

  it("makes one formatter per language and options", () => {
    const a = dateFormat("en", { month: "numeric", day: "numeric" })
    expect(dateFormat("en", { month: "numeric", day: "numeric" })).toBe(a)
    expect(dateFormat("fr", { month: "numeric", day: "numeric" })).not.toBe(a)
    expect(dateFormat("en", { month: "short", day: "numeric" })).not.toBe(a)
  })
})
