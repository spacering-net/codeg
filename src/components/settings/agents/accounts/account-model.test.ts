import { describe, expect, it } from "vitest"

import type {
  AccountMode,
  BlockReason,
  InstanceSummary,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"

import {
  ACCOUNTS_ORDER_KEY,
  accountItems,
  accountStatus,
  answerOrder,
  counts,
  defaultAccountMode,
  freshSnapshots,
  mergeInstances,
  nextTicket,
  parseEnvLines,
  reorderBackups,
  shareTargets,
  slugFromName,
  slugIssue,
  withInstance,
  withSnapshots,
  type AccountStatus,
} from "./account-model"

function instance(
  id: string,
  extra: Partial<InstanceSummary> = {}
): InstanceSummary {
  return { id, name: id, enabled: true, use_as_backup: true, ...extra }
}

function snapshot(
  id: string,
  extra: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return {
    instance: id,
    launch: { type: "ready" },
    auth: "signed_in",
    install: { type: "idle" },
    ...extra,
  }
}

function blocked(reason: BlockReason, fix?: ReadinessFix): ReadinessSnapshot {
  return snapshot("codex", { launch: { type: "blocked", reason }, fix })
}

function signedOut(id: string): ReadinessSnapshot {
  return snapshot(id, {
    launch: { type: "blocked", reason: "needs_sign_in" },
    auth: "signed_out",
    fix: "sign_in",
  })
}

function needsRepair(id: string): ReadinessSnapshot {
  return snapshot(id, {
    launch: { type: "blocked", reason: "broken" },
    fix: "repair_shared_folder",
  })
}

describe("accountStatus", () => {
  it("never reads an unknown sign-in as signed out", () => {
    const unknown = snapshot("codex", { auth: "unknown" })
    expect(accountStatus(true, unknown)).toBe("sign_in_unknown")
  })

  it("keeps an unknown sign-in unknown when blocked on signing in", () => {
    const unknown = snapshot("codex", {
      launch: { type: "blocked", reason: "needs_sign_in" },
      auth: "unknown",
      fix: "sign_in",
    })
    const signedOut = { ...unknown, auth: "signed_out" as const }
    expect(accountStatus(true, unknown)).toBe("sign_in_unknown")
    expect(accountStatus(true, signedOut)).toBe("signed_out")
  })

  it("reads each launch state", () => {
    const checking = snapshot("codex", { launch: { type: "checking" } })
    const cases: [ReadinessSnapshot, AccountStatus][] = [
      [snapshot("codex"), "signed_in"],
      [checking, "checking"],
      [blocked("needs_sign_in", "sign_in"), "signed_out"],
      [blocked("broken", "repair_shared_folder"), "needs_repair"],
      [blocked("broken"), "broken"],
      [blocked("not_installed", "install"), "unavailable"],
      [blocked("too_old", "update_mine"), "unavailable"],
      [blocked("disabled", "enable"), "disabled"],
      [blocked("unknown"), "unknown"],
    ]
    for (const [given, want] of cases) {
      expect(accountStatus(true, given)).toBe(want)
    }
  })

  it("is off for an off account, and unknown without a snapshot", () => {
    expect(accountStatus(false, snapshot("codex"))).toBe("disabled")
    expect(accountStatus(true, null)).toBeNull()
  })
})

describe("accountItems", () => {
  it("lists the default account first, named after the agent", () => {
    const list = [
      instance("codex@work", { name: "Work", account_mode: "share_history" }),
      instance("codex", { name: "codex" }),
      instance("codex@old", {
        name: "Old",
        account_mode: "separate_folder",
        removed_at: "2026-12-01T00:00:00Z",
      }),
      instance("claude_code"),
      instance("codex@home", { name: "Home", account_mode: "preset" }),
    ]
    const items = accountItems("codex", list, new Map())
    // Deleted accounts and other agents' are left out.
    expect(items.map((item) => item.id)).toEqual([
      "codex",
      "codex@work",
      "codex@home",
    ])
    expect(items[0]).toMatchObject({ name: "Codex", isDefault: true })
    expect(items[0].mode).toBeNull()
    expect(items[1]).toMatchObject({ name: "Work", mode: "share_history" })
  })

  it("reads absent flags as off, as the wire leaves them out", () => {
    const bare: InstanceSummary = { id: "codex", name: "codex" }
    const [item] = accountItems("codex", [bare], new Map())
    expect(item.enabled).toBe(false)
    expect(item.useAsBackup).toBe(false)
    expect(item.status).toBe("disabled")
  })

  it("offers sign-in and repair from the readiness fix", () => {
    const readiness = new Map([
      ["codex@work", signedOut("codex@work")],
      ["codex@team", needsRepair("codex@team")],
    ])
    const list = [
      instance("codex"),
      instance("codex@work", { account_mode: "separate_folder" }),
      instance("codex@team", { account_mode: "share_history" }),
    ]
    const items = accountItems("codex", list, readiness)
    const offers = items.map((item) => [item.offersSignIn, item.offersRepair])
    expect(offers).toEqual([
      [false, false],
      [true, false],
      [false, true],
    ])
    expect(items[2].status).toBe("needs_repair")
  })

  it("offers no sign-in for a preset, no repair unless sharing", () => {
    const readiness = new Map([
      ["codex@gateway", signedOut("codex@gateway")],
      ["codex@home", needsRepair("codex@home")],
      ["codex", needsRepair("codex")],
    ])
    const list = [
      instance("codex"),
      instance("codex@gateway", { account_mode: "preset" }),
      instance("codex@home", { account_mode: "separate_folder" }),
    ]
    const items = accountItems("codex", list, readiness)
    const offers = items.map((item) => [item.offersSignIn, item.offersRepair])
    expect(offers).toEqual([
      [false, false],
      [false, false],
      [false, false],
    ])
    // Its folder isn't shared: it just can't start.
    expect(items.map((item) => item.status)).toEqual([
      "broken",
      "signed_out",
      "broken",
    ])
  })
})

describe("reorderBackups", () => {
  it("moves the backups among their own places and leaves the rest", () => {
    const list = [
      instance("codex"),
      instance("codex@work"),
      instance("codex@personal", { use_as_backup: false }),
      instance("codex@home"),
    ]
    const next = reorderBackups(list, ["codex@home", "codex", "codex@work"])
    expect(next.map((item) => item.id)).toEqual([
      "codex@home",
      "codex",
      "codex@personal",
      "codex@work",
    ])
  })
})

describe("answer order", () => {
  it("drops a reply older than one already counted, per key", () => {
    const order = answerOrder()
    const older = nextTicket(order)
    const newer = nextTicket(order)
    expect(counts(order, "codex", newer)).toBe(true)
    expect(counts(order, "codex", older)).toBe(false)
    // Another account's newer reply doesn't hold this one back.
    expect(counts(order, "codex@work", older)).toBe(true)
  })

  it("keeps only the kind's fresh snapshots", () => {
    const order = answerOrder()
    const pushed = [
      snapshot("codex@work"),
      snapshot("claude_code"),
      { not: "a snapshot" },
    ]
    const fresh = freshSnapshots(order, nextTicket(order), pushed, "codex")
    expect(fresh.map((item) => item.instance)).toEqual(["codex@work"])
  })

  it("never lets an older refresh overwrite a newer push", () => {
    const order = answerOrder()
    const refresh = nextTicket(order)
    const push = nextTicket(order)
    let held = withSnapshots(
      new Map(),
      freshSnapshots(order, push, [snapshot("codex")], "codex")
    )
    const stale = [snapshot("codex", { auth: "signed_out" })]
    held = withSnapshots(held, freshSnapshots(order, refresh, stale, "codex"))
    expect(held.get("codex")?.auth).toBe("signed_in")
  })

  it("merges a list without undoing newer changes", () => {
    const held = [
      instance("codex@work", { name: "Work (renamed)" }),
      instance("codex"),
      instance("codex@new"),
    ]
    const fetched = [instance("codex"), instance("codex@work")]
    const take = new Set(["codex"])
    const kept = mergeInstances(held, fetched, false, take)
    expect(kept).toEqual([held[0], fetched[0], held[2]])
    const reordered = mergeInstances(held, fetched, true, take)
    expect(reordered.map((item) => item.id)).toEqual([
      "codex",
      "codex@work",
      "codex@new",
    ])
  })

  it("counts the accounts' order apart from each account", () => {
    const order = answerOrder()
    const list = nextTicket(order)
    counts(order, ACCOUNTS_ORDER_KEY, nextTicket(order))
    expect(counts(order, ACCOUNTS_ORDER_KEY, list)).toBe(false)
    expect(counts(order, "codex", list)).toBe(true)
  })

  it("puts a saved account in its place, or at the end", () => {
    const list = [instance("codex"), instance("codex@work")]
    const renamed = instance("codex@work", { name: "Work" })
    expect(withInstance(list, renamed)).toEqual([list[0], renamed])
    const added = instance("codex@home")
    expect(withInstance(list, added)).toEqual([...list, added])
  })
})

describe("the add dialog's rules", () => {
  it("starts on sharing when the kind offers it", () => {
    const cases: [AccountMode[], AccountMode | null][] = [
      [["separate_folder", "share_history"], "share_history"],
      [["preset", "separate_folder"], "separate_folder"],
      [["preset"], "preset"],
      [[], null],
    ]
    for (const [modes, want] of cases) {
      expect(defaultAccountMode(modes)).toBe(want)
    }
  })

  it("shares history only with an account that has a folder of its own", () => {
    const list = [
      instance("codex"),
      instance("codex@a", { account_mode: "separate_folder" }),
      instance("codex@b", { account_mode: "share_history" }),
      instance("codex@c", { account_mode: "preset" }),
    ]
    const items = accountItems("codex", list, new Map())
    const ids = (mode: AccountMode) =>
      shareTargets(mode, items).map((item) => item.id)
    expect(ids("share_history")).toEqual(["codex", "codex@a"])
    expect(ids("preset")).toEqual(["codex", "codex@a", "codex@b"])
    expect(ids("separate_folder")).toEqual([])
  })

  it("suggests a slug from the name", () => {
    expect(slugFromName("Work Account")).toBe("work-account")
    expect(slugFromName("  Café #2 ")).toBe("cafe-2")
    expect(slugFromName("工作")).toBe("")
    expect(slugFromName("x".repeat(50))).toHaveLength(40)
  })

  it("refuses empty, malformed and used slugs, deleted ones' too", () => {
    const used = new Set(["codex", "codex@work", "codex@old"])
    expect(slugIssue("codex", "", used)).toBe("empty")
    expect(slugIssue("codex", "Work", used)).toBe("invalid")
    expect(slugIssue("codex", "-work", used)).toBe("invalid")
    expect(slugIssue("codex", "work", used)).toBe("taken")
    expect(slugIssue("codex", "old", used)).toBe("taken")
    expect(slugIssue("codex", "home-2", used)).toBeNull()
  })

  it("reads KEY=VALUE lines and points at the others", () => {
    const parsed = parseEnvLines("A=1\n\n# note\n B = two \nnope\n=x")
    expect(parsed.env).toEqual({ A: "1", B: "two" })
    expect(parsed.badLines).toEqual([5, 6])
  })
})
