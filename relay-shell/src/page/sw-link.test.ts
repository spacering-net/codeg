// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { takeRateLimited } from "./sw-link.ts"

const KEY = "codeg-relay:test-step"

beforeEach(() => {
  sessionStorage.clear()
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe("takeRateLimited", () => {
  it("allows one run per interval", () => {
    expect(takeRateLimited(KEY, 1_000, 10_000)).toBe(true)
    expect(takeRateLimited(KEY, 1_000, 10_500)).toBe(false)
    expect(takeRateLimited(KEY, 1_000, 11_000)).toBe(true)
    expect(takeRateLimited(KEY, 1_000, 11_999)).toBe(false)
  })

  it("does not trust a garbled or future record", () => {
    sessionStorage.setItem(KEY, "nope")
    expect(takeRateLimited(KEY, 1_000, 10_000)).toBe(true)
    sessionStorage.setItem(KEY, "20000")
    expect(takeRateLimited(KEY, 1_000, 10_000)).toBe(true)
  })

  it("refuses a run it cannot record", () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError")
    })
    expect(takeRateLimited(KEY, 1_000, 10_000)).toBe(false)
    expect(takeRateLimited(KEY, 1_000, 20_000)).toBe(false)
  })
})
