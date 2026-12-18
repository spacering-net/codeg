// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  backoffDelay,
  errorCode,
  isTransient,
  pairingErrorKind,
  resumeErrorKind,
  retryCap,
} from "./errors.ts"

describe("errorCode", () => {
  it("reads a string code", () => {
    expect(errorCode({ code: "denied" })).toBe("denied")
    expect(errorCode({ code: 3 })).toBeNull()
    expect(errorCode(new Error("x"))).toBeNull()
    expect(errorCode(null)).toBeNull()
    expect(errorCode("denied")).toBeNull()
  })
})

describe("pairingErrorKind", () => {
  it("keeps the codes the user can act on", () => {
    const codes = [
      "superseded",
      "denied",
      "timeout",
      "expired",
      "gate_rejected",
      "host_identity",
      "over_limit",
      "rate_limited",
    ]
    for (const code of codes) {
      expect(pairingErrorKind(code, false)).toBe(code)
      expect(pairingErrorKind(code, true)).toBe(code)
    }
  })

  it("reports a lost connection before the code as such", () => {
    expect(pairingErrorKind("host_offline", false)).toBe("host_offline")
    expect(pairingErrorKind("protocol", false)).toBe("protocol")
    expect(pairingErrorKind("unreachable", false)).toBe("unreachable")
    expect(pairingErrorKind(null, false)).toBe("unreachable")
  })

  it("calls any loss after the code was shown an interruption", () => {
    for (const code of ["host_offline", "protocol", "unreachable", null]) {
      expect(pairingErrorKind(code, true)).toBe("interrupted")
    }
  })
})

describe("resumeErrorKind", () => {
  it("maps resume failures", () => {
    expect(resumeErrorKind("unknown_device")).toBe("unknown_device")
    expect(resumeErrorKind("host_offline")).toBe("host_offline")
    expect(resumeErrorKind("protocol")).toBe("protocol")
    expect(resumeErrorKind("unreachable")).toBe("unreachable")
    expect(resumeErrorKind("over_limit")).toBe("over_limit")
    expect(resumeErrorKind("rate_limited")).toBe("rate_limited")
    expect(resumeErrorKind(null)).toBe("unreachable")
  })

  it("retries only what can heal by itself", () => {
    expect(isTransient("host_offline")).toBe(true)
    expect(isTransient("unreachable")).toBe(true)
    expect(isTransient("over_limit")).toBe(true)
    expect(isTransient("rate_limited")).toBe(true)
    expect(isTransient("unknown_device")).toBe(false)
    expect(isTransient("protocol")).toBe(false)
  })
})

describe("backoffDelay", () => {
  const middle = () => 0.5

  it("doubles from 1 s up to 30 s", () => {
    const delays = [0, 1, 2, 3, 4, 5, 6, 20].map((n) => backoffDelay(n, middle))
    const seconds = [1, 2, 4, 8, 16, 30, 30, 30]
    expect(delays).toEqual(seconds.map((s) => s * 1_000))
  })

  it("jitters by up to 20 %", () => {
    expect(backoffDelay(0, () => 0)).toBe(800)
    expect(backoffDelay(0, () => 1)).toBe(1_200)
    expect(backoffDelay(-3, middle)).toBe(1_000)
  })

  it("waits longer after a limit: 15 s doubling up to 2 min", () => {
    for (const kind of ["over_limit", "rate_limited"] as const) {
      const delays = [0, 1, 2, 3, 9].map((n) => backoffDelay(n, middle, kind))
      const seconds = [15, 30, 60, 120, 120]
      expect(delays).toEqual(seconds.map((s) => s * 1_000))
    }
    expect(backoffDelay(0, middle, "host_offline")).toBe(1_000)
  })
})

describe("retryCap", () => {
  it("reads the cap a resume failure carries", () => {
    expect(retryCap({ code: "host_offline", retryCapMs: 5_000 })).toBe(5_000)
    expect(retryCap({ code: "host_offline", retryCapMs: null })).toBeNull()
    expect(retryCap({ code: "host_offline" })).toBeNull()
    expect(retryCap({ retryCapMs: -1 })).toBeNull()
    expect(retryCap({ retryCapMs: Number.NaN })).toBeNull()
    expect(retryCap(null)).toBeNull()
  })
})
