import { describe, expect, it } from "vitest"

import {
  FEATURED_AGENT_KINDS,
  defaultReadyInstance,
  groupReadiness,
  instanceKind,
  instanceLabel,
  isDetected,
  isReady,
  isSettling,
  readinessStatus,
  upsertSnapshot,
  upsertSnapshots,
} from "./readiness-status"
import {
  needsSignIn,
  notInstalled,
  ready,
  readinessFixture,
  readinessFor,
} from "./test-fixtures"

describe("readinessStatus", () => {
  it.each([
    ["ready", "ready"],
    ["checking", "checking"],
    ["blocked", "too_old"],
    ["installing", "installing"],
    ["install_failed", "install_failed"],
    ["unknown_reason", "unknown"],
  ] as const)("reads readiness.%s.json as %s", (fixture, status) => {
    expect(readinessStatus(readinessFixture(fixture))).toBe(status)
  })

  it("maps every block reason to its own state", () => {
    const blocked = (reason: string) =>
      readinessStatus({
        ...notInstalled("codex"),
        launch: {
          type: "blocked",
          reason: reason as "disabled",
        },
      })
    expect(blocked("disabled")).toBe("disabled")
    expect(blocked("not_installed")).toBe("not_installed")
    expect(blocked("needs_runtime")).toBe("needs_runtime")
    expect(blocked("too_old")).toBe("too_old")
    expect(blocked("needs_sign_in")).toBe("needs_sign_in")
    expect(blocked("broken")).toBe("broken")
    expect(blocked("unknown")).toBe("unknown")
  })

  it("shows an install in progress over a ready launch", () => {
    expect(
      readinessStatus({
        ...ready("codex"),
        install: { type: "installing", progress: 10 },
      })
    ).toBe("installing")
  })

  it("keeps a launchable instance ready when its update failed", () => {
    expect(
      readinessStatus({
        ...ready("codex"),
        install: { type: "failed", log: "boom" },
      })
    ).toBe("ready")
  })
})

describe("readiness predicates", () => {
  it("counts only a ready launch as ready", () => {
    expect(isReady(readinessFixture("ready"))).toBe(true)
    expect(isReady(readinessFixture("checking"))).toBe(false)
    expect(isReady(readinessFixture("blocked"))).toBe(false)
  })

  it("settles once installs and checks are over", () => {
    expect(isSettling(readinessFixture("checking"))).toBe(true)
    expect(isSettling(readinessFixture("installing"))).toBe(true)
    expect(isSettling(readinessFixture("ready"))).toBe(false)
    expect(isSettling(readinessFixture("install_failed"))).toBe(false)
  })

  it("treats a found binary or a found-only reason as detected", () => {
    expect(isDetected(readinessFixture("ready"))).toBe(true)
    expect(isDetected(readinessFixture("blocked"))).toBe(true)
    expect(isDetected(readinessFixture("installing"))).toBe(true)
    expect(isDetected(needsSignIn("codex"))).toBe(true)
    expect(isDetected(notInstalled("kiro"))).toBe(false)
    expect(
      isDetected({
        ...notInstalled("kiro"),
        launch: { type: "blocked", reason: "disabled" },
      })
    ).toBe(false)
  })

  it("splits instance ids into kind and label", () => {
    expect(instanceKind("codex@work")).toBe("codex")
    expect(instanceKind("claude_code")).toBe("claude_code")
    expect(instanceLabel("claude_code")).toBe("Claude Code")
    expect(instanceLabel("codex@work")).toBe("Codex (work)")
  })
})

describe("groupReadiness", () => {
  it("lists the featured agents first, in the fixed order", () => {
    const snapshots = [
      notInstalled("gemini"),
      ready("open_code"),
      notInstalled("pi"),
      needsSignIn("codex"),
      readinessFixture("ready"), // claude_code
    ]
    const { featured } = groupReadiness(snapshots)
    expect(featured.map((s) => s.instance)).toEqual([
      "claude_code",
      "codex",
      "pi",
      "open_code",
      "gemini",
    ])
    expect(FEATURED_AGENT_KINDS).toEqual([
      "claude_code",
      "codex",
      "pi",
      "open_code",
      "gemini",
    ])
  })

  it("sorts the other detected agents by state, never by vendor", () => {
    const snapshots = [
      readinessFor("cline", "blocked"), // too old
      needsSignIn("grok"),
      ready("kimi_code"),
      readinessFor("hermes", "checking"),
      notInstalled("kiro"),
    ]
    const { detected, more } = groupReadiness(snapshots)
    expect(detected.map((s) => s.instance)).toEqual([
      "kimi_code",
      "hermes",
      "grok",
      "cline",
    ])
    expect(more.map((s) => s.instance)).toEqual(["kiro"])
  })

  it("keeps an added instance of a featured kind out of the featured rows", () => {
    const { featured, detected } = groupReadiness([
      needsSignIn("codex"),
      ready("codex@work"),
    ])
    expect(featured.map((s) => s.instance)).toEqual(["codex"])
    expect(detected.map((s) => s.instance)).toEqual(["codex@work"])
  })
})

describe("defaultReadyInstance", () => {
  it("is the first ready featured agent", () => {
    expect(
      defaultReadyInstance([
        ready("kimi_code"),
        ready("open_code"),
        ready("codex"),
        needsSignIn("claude_code"),
      ])?.instance
    ).toBe("codex")
  })

  it("falls back to any ready agent, and to none", () => {
    expect(
      defaultReadyInstance([needsSignIn("codex"), ready("kimi_code")])?.instance
    ).toBe("kimi_code")
    expect(defaultReadyInstance([needsSignIn("codex")])).toBeNull()
  })
})

describe("upsertSnapshot", () => {
  it("replaces the instance's snapshot in place, or appends it", () => {
    const list = [needsSignIn("codex"), notInstalled("pi")]
    const replaced = upsertSnapshot(list, ready("codex"))
    expect(replaced.map((s) => s.instance)).toEqual(["codex", "pi"])
    expect(isReady(replaced[0])).toBe(true)
    expect(list[0].launch.type).toBe("blocked")
    expect(
      upsertSnapshot(list, ready("gemini")).map((s) => s.instance)
    ).toEqual(["codex", "pi", "gemini"])
  })
})

describe("upsertSnapshots", () => {
  it("lays what changed meanwhile over an older list", () => {
    const list = [
      readinessFor("codex", "checking"),
      notInstalled("pi"),
      ready("kiro"),
    ]
    const merged = upsertSnapshots(list, [ready("codex"), needsSignIn("grok")])
    expect(merged.map((s) => [s.instance, readinessStatus(s)])).toEqual([
      ["codex", "ready"],
      ["pi", "not_installed"],
      ["kiro", "ready"],
      ["grok", "needs_sign_in"],
    ])
    expect(readinessStatus(list[0])).toBe("checking")
    expect(upsertSnapshots(list, [])).toEqual(list)
  })
})
