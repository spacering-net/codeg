import { describe, expect, it } from "vitest"

import {
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import type { BlockReason, ReadinessSnapshot } from "@/lib/agent-contract"

import {
  acceptInstallSnapshot,
  chooseResult,
  directFix,
  failureReason,
  installView,
} from "./install-model"

function installing(progress?: number): ReadinessSnapshot {
  return { ...notInstalled("codex"), install: { type: "installing", progress } }
}

function failed(log: string): ReadinessSnapshot {
  return { ...notInstalled("codex"), install: { type: "failed", log } }
}

function blocked(reason: BlockReason): ReadinessSnapshot {
  return { ...notInstalled("codex"), launch: { type: "blocked", reason } }
}

describe("acceptInstallSnapshot", () => {
  const at60 = installing(60)
  const at5 = installing(5)

  it("always takes a pushed event", () => {
    expect(acceptInstallSnapshot(at60, at5, "event")).toBe(true)
    expect(acceptInstallSnapshot(null, failed("x"), "event")).toBe(true)
  })

  it("takes the first answer", () => {
    expect(acceptInstallSnapshot(null, at5, "response")).toBe(true)
  })

  it("drops an answer still saying installing once an event came", () => {
    // It would move the progress back…
    expect(acceptInstallSnapshot(at60, at5, "response")).toBe(false)
    // …or a finished install back to running.
    expect(acceptInstallSnapshot(failed("x"), at5, "response")).toBe(false)
  })

  it("takes an answer that says how the install ended", () => {
    expect(acceptInstallSnapshot(at60, ready("codex"), "response")).toBe(true)
  })
})

describe("installView", () => {
  const idle = { started: true, pending: false, snapshot: null, error: null }

  it("shows the plan until Install is pressed", () => {
    expect(installView({ ...idle, started: false })).toEqual({
      phase: "plan",
    })
  })

  it("is installing until something says otherwise", () => {
    expect(installView({ ...idle, pending: true })).toEqual({
      phase: "installing",
    })
    expect(installView({ ...idle, snapshot: installing(30) })).toEqual({
      phase: "installing",
      install: { type: "installing", progress: 30 },
    })
  })

  it("fails with the snapshot's log, or the request's error", () => {
    expect(installView({ ...idle, snapshot: failed("boom") })).toEqual({
      phase: "failed",
      log: "boom",
      error: null,
    })
    expect(installView({ ...idle, error: "disk full" })).toEqual({
      phase: "failed",
      log: null,
      error: "disk full",
    })
  })

  it("succeeds once the install is idle again", () => {
    expect(installView({ ...idle, snapshot: ready("codex") })).toEqual({
      phase: "succeeded",
    })
    // Not while the request is still out.
    expect(
      installView({ ...idle, pending: true, snapshot: ready("codex") })
    ).toEqual({ phase: "installing" })
  })
})

describe("a cancelled install", () => {
  it("goes back to the plan", () => {
    expect(
      installView({
        started: true,
        pending: false,
        snapshot: notInstalled("codex"),
        error: null,
      })
    ).toEqual({ phase: "plan" })
  })
})

describe("failureReason", () => {
  it("is the log's last non-empty line", () => {
    const log = "fetching\nerror: 404 Not Found\n\n"
    expect(failureReason(log)).toBe("error: 404 Not Found")
    expect(failureReason("one line")).toBe("one line")
  })

  it("is null for an empty log", () => {
    expect(failureReason("")).toBeNull()
    expect(failureReason(" \n\t\n")).toBeNull()
    expect(failureReason(null)).toBeNull()
  })
})

describe("directFix", () => {
  it("keeps the fixes a prerequisite can apply in place", () => {
    expect(directFix("install_runtime")).toBe("install_runtime")
    expect(directFix("enable")).toBe("enable")
  })

  it("drops flows of their own and unknown fixes", () => {
    expect(directFix("install")).toBeNull()
    expect(directFix("choose_binary")).toBeNull()
    expect(directFix("sign_in")).toBeNull()
    expect(directFix("unknown")).toBeNull()
    expect(directFix(null)).toBeNull()
    expect(directFix(undefined)).toBeNull()
  })
})

describe("chooseResult", () => {
  it("reads a chosen binary's snapshot", () => {
    expect(chooseResult(ready("codex"))).toBe("used")
    expect(chooseResult(blocked("too_old"))).toBe("too_old")
    expect(chooseResult(blocked("broken"))).toBe("broken")
    expect(chooseResult(blocked("not_installed"))).toBe("not_found")
  })

  it("uses a binary whose next step is something else", () => {
    expect(chooseResult(blocked("needs_sign_in"))).toBe("used")
    expect(chooseResult(blocked("needs_runtime"))).toBe("used")
  })
})
