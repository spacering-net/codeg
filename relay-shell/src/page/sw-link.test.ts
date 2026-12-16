// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { takeRateLimited, unsubscribePush } from "./sw-link.ts"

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

describe("unsubscribePush", () => {
  it("ends an existing subscription", async () => {
    const unsubscribe = vi.fn(async () => true)
    const subscription = { unsubscribe } as unknown as PushSubscription
    const getSubscription = vi.fn(async () => subscription)
    const registration = { pushManager: { getSubscription } }
    expect(await unsubscribePush(registration)).toBe(true)
    expect(unsubscribe).toHaveBeenCalledTimes(1)
  })

  it("does nothing without a subscription or without push", async () => {
    const getSubscription = vi.fn(async () => null)
    const registration = { pushManager: { getSubscription } }
    expect(await unsubscribePush(registration)).toBe(false)
    expect(await unsubscribePush({})).toBe(false)
    expect(await unsubscribePush(null)).toBe(false)
  })

  it("swallows a failure", async () => {
    const getSubscription = vi.fn(async () => {
      throw new Error("denied")
    })
    const registration = { pushManager: { getSubscription } }
    expect(await unsubscribePush(registration)).toBe(false)
  })
})
