import { describe, expect, it } from "vitest"

import type { UsageReport, UsageState } from "@/lib/types"
import {
  compactAccountBadge,
  headlineWindows,
  isPrimaryAccountWindow,
  maskAccount,
  modelMatchesWindowScope,
  orderWindows,
  pickHeadlineWindow,
  popoverWindows,
  reportsInAgentOrder,
  resetPhrase,
  shownPercent,
  sortReports,
  usageTone,
} from "./format"

function report(id: string, state: UsageState): UsageReport {
  return {
    id,
    source: "codex",
    provider_name: null,
    account_label: null,
    plan_label: null,
    agents: [],
    state,
    checked_at: null,
    succeeded_at: null,
    live_at: null,
    refresh: "auto",
    retry_at: null,
    next_read_at: null,
    fetching: false,
    rejections: [],
  }
}

const win = (used: number) => ({
  id: `w${used}`,
  kind: "session" as const,
  label: "",
  scope_label: null,
  used_percent: used,
  resets_at: null,
  duration_mins: 300,
  model_scope: [],
})

describe("sortReports", () => {
  it("puts current figures first by strain, then unread, then failures", () => {
    const sorted = sortReports([
      report("failed", {
        kind: "unavailable",
        problem: { kind: "not_signed_in" },
        last: null,
      }),
      report("calm", {
        kind: "available",
        windows: [win(10)],
        balances: [],
        reset_credits: null,
      }),
      report("unread", { kind: "not_fetched" }),
      report("tight", {
        kind: "available",
        windows: [win(92), win(3)],
        balances: [],
        reset_credits: null,
      }),
    ])
    expect(sorted.map((r) => r.id)).toEqual([
      "tight",
      "calm",
      "unread",
      "failed",
    ])
  })
})

describe("headlineWindows", () => {
  it("takes each account's most strained window, current figures only", () => {
    const available = (id: string, used: number[]) =>
      report(id, {
        kind: "available",
        windows: used.map(win),
        balances: [],
        reset_credits: null,
      })
    const picks = headlineWindows([
      available("calm", [10, 30]),
      available("tight", [41, 92]),
      available("middle", [71]),
      report("stale", {
        kind: "unavailable",
        problem: { kind: "not_signed_in" },
        last: {
          windows: [win(99)],
          balances: [],
          reset_credits: null,
        },
      }),
      available("balance-only", []),
    ])
    expect(
      picks.map((p) => [p.report.id, p.window?.used_percent ?? null])
    ).toEqual([
      ["calm", 30],
      ["tight", 92],
      ["middle", 71],
      ["balance-only", null],
    ])
  })

  it("picks primary account-wide windows over model-scoped sub-limits and reports exhausted sub-limits separately", () => {
    const claude = report("claude:main", {
      kind: "available",
      windows: [
        { ...win(61), id: "weekly", kind: "weekly", label: "Weekly" },
        {
          ...win(100),
          id: "weekly_model:fable",
          kind: "weekly",
          label: "Weekly",
          scope_label: "Fable",
          model_scope: ["fable"],
        },
        {
          ...win(100),
          id: "monthly_spend",
          kind: "monthly",
          label: "Extra usage",
        },
      ],
      balances: [],
      reset_credits: null,
    })
    const [pick] = headlineWindows([claude])
    expect(pick.window?.id).toBe("weekly")
    expect(pick.window?.used_percent).toBe(61)
    expect(pick.exhaustedScoped.map((w) => w.id)).toEqual([
      "weekly_model:fable",
    ])
    expect(
      pickHeadlineWindow(
        claude.state.kind === "available" ? claude.state.windows : []
      ).window?.id
    ).toBe("weekly")
  })

  it("falls back to spend-only windows when no quota window exists", () => {
    const spendOnly = report("claude:spend", {
      kind: "available",
      windows: [
        {
          ...win(45),
          id: "monthly_spend",
          kind: "monthly",
          label: "Extra usage",
        },
      ],
      balances: [],
      reset_credits: null,
    })
    const [pick] = headlineWindows([spendOnly])
    expect(pick.window?.id).toBe("monthly_spend")
    expect(pick.window?.used_percent).toBe(45)
  })

  it("falls back to scoped model-group windows when a provider has no account-wide window (Antigravity)", () => {
    const agy = {
      ...report("antigravity:1", {
        kind: "available",
        windows: [
          {
            ...win(20),
            id: "agy:gemini-weekly",
            kind: "weekly" as const,
            scope_label: "Gemini",
            model_scope: ["gemini"],
          },
          {
            ...win(80),
            id: "agy:3p-5h",
            kind: "session" as const,
            scope_label: "Claude / GPT",
            model_scope: ["claude", "gpt"],
          },
        ],
        balances: [],
        reset_credits: null,
      }),
      source: "antigravity" as const,
    }
    const [pick] = headlineWindows([agy])
    expect(pick.window?.id).toBe("agy:3p-5h")
    expect(pick.window?.used_percent).toBe(80)
    expect(pick.exhaustedScoped).toEqual([])
  })

  it("supports highest, session, and weekly status-bar headline modes with graceful fallbacks", () => {
    const claudeWindows = [
      {
        ...win(18),
        id: "five_hour",
        kind: "session" as const,
        label: "5 hours",
      },
      { ...win(61), id: "weekly", kind: "weekly" as const, label: "Weekly" },
      {
        ...win(100),
        id: "weekly_model:fable",
        kind: "weekly" as const,
        label: "Weekly",
        scope_label: "Fable",
        model_scope: ["fable"],
      },
      {
        ...win(100),
        id: "monthly_spend",
        kind: "monthly" as const,
        label: "Extra usage",
      },
    ]
    const highest = pickHeadlineWindow(claudeWindows, "highest")
    expect(highest.window?.id).toBe("weekly_model:fable")
    expect(highest.window?.used_percent).toBe(100)
    expect(highest.exhaustedScoped).toEqual([])

    const session = pickHeadlineWindow(claudeWindows, "session")
    expect(session.window?.id).toBe("five_hour")
    expect(session.window?.used_percent).toBe(18)
    expect(session.exhaustedScoped.map((w) => w.id)).toEqual([
      "weekly_model:fable",
    ])

    const weekly = pickHeadlineWindow(claudeWindows, "weekly")
    expect(weekly.window?.id).toBe("weekly")
    expect(weekly.window?.used_percent).toBe(61)
    expect(weekly.exhaustedScoped.map((w) => w.id)).toEqual([
      "weekly_model:fable",
    ])

    // Provider with only scoped model-group windows (Antigravity) still honors session/weekly mode.
    const agyWindows = [
      {
        ...win(21),
        id: "agy:gemini-5h",
        kind: "session" as const,
        scope_label: "Gemini",
        model_scope: ["gemini"],
      },
      {
        ...win(67),
        id: "agy:gemini-weekly",
        kind: "weekly" as const,
        scope_label: "Gemini",
        model_scope: ["gemini"],
      },
    ]
    expect(pickHeadlineWindow(agyWindows, "session").window?.id).toBe(
      "agy:gemini-5h"
    )
    expect(pickHeadlineWindow(agyWindows, "weekly").window?.id).toBe(
      "agy:gemini-weekly"
    )

    // Provider without a 5-hour window (Grok) falls back to its primary window.
    const grokWindows = [
      { ...win(5), id: "weekly", kind: "weekly" as const, label: "Weekly" },
    ]
    expect(pickHeadlineWindow(grokWindows, "session").window?.id).toBe("weekly")
  })
})

describe("reportsInAgentOrder", () => {
  it("follows the agent list, by the first agent drawing on each account", () => {
    const empty = { kind: "not_fetched" } as const
    const with_ = (id: string, agents: UsageReport["agents"]) => ({
      ...report(id, empty),
      agents,
    })
    const ordered = reportsInAgentOrder(
      [
        with_("deepseek", ["open_code", "claude_code"]),
        with_("codex", []),
        // Its own agent is listed: the vendor's agent does not count.
        with_("claude-adapter", ["custom:claude-acp"]),
        with_("kimi", ["kimi_code"]),
        with_("orphan", []),
      ],
      ["claude_code", "kimi_code", "codex", "custom:claude-acp", "open_code"],
      (r) =>
        r.id === "codex"
          ? "codex"
          : r.id === "claude-adapter"
            ? "claude_code"
            : null
    )
    expect(ordered.map((r) => r.id)).toEqual([
      "deepseek",
      "kimi",
      "codex",
      "claude-adapter",
      "orphan",
    ])
  })
})

describe("readings", () => {
  it("colours by what is used and prints either way", () => {
    expect(usageTone(69)).toBe("ok")
    expect(usageTone(70)).toBe("warn")
    expect(usageTone(90)).toBe("danger")
    expect(shownPercent(92.4, "used")).toBe(92)
    expect(shownPercent(92.4, "left")).toBe(8)
    expect(shownPercent(120, "left")).toBe(0)
  })

  it("says a near reset in hours and minutes", () => {
    const now = Date.parse("2026-12-06T10:00:00Z")
    expect(resetPhrase("2026-12-06T11:48:00Z", now, "en")).toEqual({
      kind: "in",
      hours: 1,
      minutes: 48,
    })
    expect(resetPhrase("2026-12-09T11:48:00Z", now, "en")?.kind).toBe("at")
    expect(resetPhrase("nope", now, "en")).toBeNull()
  })

  it("names the date, not the weekday, once the weekday is today's again", () => {
    // A Tuesday evening; the reset is next Tuesday, a few minutes short of a
    // week away. "Tue 21:32" would read as today.
    const now = new Date(2026, 11, 8, 22, 0).getTime()
    const nextWeek = new Date(2026, 11, 15, 21, 32).toISOString()
    const text = resetPhrase(nextWeek, now, "en-US")
    expect(text).toEqual({
      kind: "at",
      text: new Date(nextWeek).toLocaleString("en-US", {
        month: "numeric",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      }),
    })
    expect(text?.kind === "at" && text.text).not.toMatch(/Tue/)
    // Within six days the weekday still says it.
    const friday = new Date(2026, 11, 11, 9, 0).toISOString()
    const near = resetPhrase(friday, now, "en-US")
    expect(near?.kind === "at" && near.text).toMatch(/Fri/)
  })

  it("orders windows by period (primary before scoped) and masks accounts", () => {
    const ordered = orderWindows([
      {
        ...win(100),
        id: "weekly_model:fable",
        kind: "weekly",
        scope_label: "Fable",
        model_scope: ["fable"],
      },
      { ...win(61), id: "weekly", kind: "weekly" },
      { ...win(12), id: "five_hour" },
    ])
    expect(ordered.map((w) => w.id)).toEqual([
      "five_hour",
      "weekly",
      "weekly_model:fable",
    ])
    expect(isPrimaryAccountWindow(ordered[0])).toBe(true)
    expect(isPrimaryAccountWindow(ordered[2])).toBe(false)
    expect(maskAccount("alice@example.com")).toBe("a•••@example.com")
    expect(maskAccount("Team")).toBe("Team")
  })

  it("caps popover windows while keeping primary windows ahead of scoped ones", () => {
    const windows = popoverWindows(
      [
        {
          ...win(100),
          id: "weekly_model:fable",
          kind: "weekly",
          scope_label: "Fable",
        },
        {
          ...win(55),
          id: "weekly_model:sonnet",
          kind: "weekly",
          scope_label: "Sonnet",
        },
        { ...win(61), id: "weekly", kind: "weekly" },
        { ...win(15), id: "five_hour", kind: "session" },
        { ...win(95), id: "monthly_spend", kind: "monthly" },
      ],
      4
    )
    expect(windows.map((w) => w.id)).toEqual([
      "five_hour",
      "weekly",
      "weekly_model:fable",
      "weekly_model:sonnet",
    ])
  })

  it("derives compact account badges only when multiple accounts share a source", () => {
    const single = {
      ...report("claude:1", { kind: "not_fetched" }),
      source: "claude" as const,
      agents: ["custom:claude-code-3" as const],
    }
    expect(compactAccountBadge(single, 1)).toBeNull()
    expect(compactAccountBadge(single, 2)).toBe("#3")
    expect(
      compactAccountBadge({ ...single, agents: ["claude_code"] }, 2)
    ).toBeNull()
    // A custom label equal to a vendor name must not fall through to a shorter prefix ("Code").
    const vendorNamed = {
      ...single,
      agents: ["custom:claude-code" as const],
    }
    expect(compactAccountBadge(vendorNamed, 2)).toBe("Claude …")
  })

  it("matches model ids against scoped window labels and model_scope tokens", () => {
    const sonnet = {
      ...win(40),
      id: "weekly_model:sonnet",
      kind: "weekly" as const,
      scope_label: "Sonnet",
      model_scope: ["sonnet"],
    }
    const agyGemini = {
      ...win(20),
      id: "agy:gemini-weekly",
      kind: "weekly" as const,
      scope_label: "Gemini",
      model_scope: [],
    }
    const agyThirdParty = {
      ...win(45),
      id: "agy:3p-5h",
      kind: "session" as const,
      scope_label: "Claude and GPT",
      model_scope: [],
    }
    expect(modelMatchesWindowScope("claude-sonnet-4-6", sonnet)).toBe(true)
    expect(modelMatchesWindowScope("claude-opus-4-6", sonnet)).toBe(false)
    expect(modelMatchesWindowScope("gemini-2.5-pro", agyGemini)).toBe(true)
    expect(modelMatchesWindowScope("claude-opus-4-6", agyThirdParty)).toBe(true)
    expect(modelMatchesWindowScope("gemini-2.5-pro", agyThirdParty)).toBe(false)
    expect(modelMatchesWindowScope(null, sonnet)).toBe(false)
  })
})
