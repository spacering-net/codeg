import { describe, expect, it } from "vitest"

import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"
import type { PickOutcome } from "@/lib/agent-contract"

import {
  FEATURED_AGENT_KINDS,
  agentReadiness,
  defaultReadyInstance,
  groupReadiness,
  instanceKind,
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

  it("takes the agent out of an instance id", () => {
    expect(instanceKind("codex@work")).toBe("codex")
    expect(instanceKind("claude_code")).toBe("claude_code")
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

describe("agentReadiness", () => {
  it("is one snapshot per agent, as it is while its sources aren't known", () => {
    const own = needsSignIn("claude_code")
    expect(
      agentReadiness([own, ready("claude_code@work"), ready("codex")], null)
    ).toEqual([own, ready("codex")])
  })

  it("is ready on a model provider, signed in or not", () => {
    const [agent] = agentReadiness(
      [needsSignIn("claude_code")],
      [claude([source("claude_code@glm", { source_type: "provider" })])]
    )
    expect(isReady(agent)).toBe(true)
    expect(agent.fix).toBeUndefined()
  })

  it("has nothing to start on without a source, or while they need a sign-in", () => {
    const removed = agentReadiness([ready("claude_code")], [claude([])])[0]
    expect(readinessStatus(removed)).toBe("needs_sign_in")
    expect(removed.fix).toBe("sign_in")
    const signedOut = claude([source("claude_code")], {
      next: { type: "no_source", why: { type: "sign_in_needed" } },
    })
    expect(
      isReady(agentReadiness([ready("claude_code")], [signedOut])[0])
    ).toBe(false)
  })

  it("isn't signed in to while all it has are keys that aren't let in", () => {
    const refused = claude(
      [
        source("claude_code@glm", {
          source_type: "provider",
          key_hint: "1f2a",
        }),
        source("claude_code@work", { enabled: false }),
      ],
      { next: { type: "no_source", why: { type: "sign_in_needed" } } }
    )
    for (const own of [ready("claude_code"), needsSignIn("claude_code")]) {
      const [agent] = agentReadiness([own], [refused])
      expect(readinessStatus(agent)).toBe("needs_sign_in")
      expect(agent.fix).toBeUndefined()
    }
  })

  // Which one to turn on again is the user's to say.
  it("isn't ready while all of its sources are off, and no fix does it", () => {
    const off = claude([source("claude_code", { enabled: false })], {
      next: { type: "no_source", why: { type: "all_off" } },
    })
    for (const own of [ready("claude_code"), needsSignIn("claude_code")]) {
      const [agent] = agentReadiness([own], [off])
      expect(isReady(agent)).toBe(false)
      expect(agent.fix).toBeUndefined()
    }
  })

  it("stays set up while its allowance is used up, or it has to be asked", () => {
    const outcomes: PickOutcome[] = [
      { type: "no_source", why: { type: "all_out" } },
      { type: "ask_user", candidates: ["claude_code"] },
    ]
    for (const next of outcomes) {
      const kinds = [claude([source("claude_code")], { next })]
      const [agent] = agentReadiness([ready("claude_code")], kinds)
      expect(isReady(agent)).toBe(true)
    }
  })

  it("leaves what is wrong with the agent itself", () => {
    const missing = notInstalled("claude_code")
    expect(
      agentReadiness([missing], [claude([source("claude_code")])])
    ).toEqual([missing])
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
