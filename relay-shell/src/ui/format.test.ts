// @vitest-environment node

import { describe, expect, it } from "vitest"

import { formatRemaining, formatSas } from "./format.ts"

describe("formatSas", () => {
  it("splits a six-digit code in two", () => {
    expect(formatSas("482913")).toBe("482 913")
    expect(formatSas("012345")).toBe("012 345")
  })

  it("leaves anything else as it is", () => {
    expect(formatSas("12345")).toBe("12345")
  })
})

describe("formatRemaining", () => {
  it("shows minutes and seconds, rounding up", () => {
    expect(formatRemaining(120_000)).toBe("2:00")
    expect(formatRemaining(61_001)).toBe("1:02")
    expect(formatRemaining(9_000)).toBe("0:09")
  })

  it("never goes negative", () => {
    expect(formatRemaining(-5_000)).toBe("0:00")
  })
})
