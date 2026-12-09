import { describe, expect, it } from "vitest"

import type { UsageReport, UsageState } from "@/lib/types"
import {
  maskAccount,
  orderWindows,
  resetPhrase,
  shownPercent,
  statusSummaryWindows,
  reportsInAgentOrder,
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

describe("statusSummaryWindows", () => {
  const monthly = { ...win(47), id: "monthly" }
  const primary = { ...win(0), id: "cursor:auto" }
  const other = { ...win(100), id: "cursor:api" }

  it.each([
    {
      windows: [monthly, other, primary],
      headline: primary,
      rows: [primary, other],
    },
    { windows: [monthly, primary], headline: primary, rows: [primary] },
    { windows: [monthly, other], headline: monthly, rows: [monthly, other] },
    { windows: [other], headline: undefined, rows: [other] },
    { windows: [monthly], headline: monthly, rows: [monthly] },
    { windows: [], headline: undefined, rows: [] },
  ])(
    "uses the reported Cursor pools for $windows",
    ({ windows, headline, rows }) => {
      const cursor = report("cursor:1", {
        kind: "available",
        windows,
        balances: [],
        reset_credits: null,
      })
      expect(statusSummaryWindows({ ...cursor, source: "cursor" })).toEqual({
        headline,
        windows: rows,
      })
    }
  )

  it("keeps the two most strained windows for other sources", () => {
    const codex = report("codex:1", {
      kind: "available",
      windows: [win(30), win(90), win(55)],
      balances: [],
      reset_credits: null,
    })
    expect(statusSummaryWindows(codex)).toEqual({
      headline: win(90),
      windows: [win(90), win(55)],
    })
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

  it("orders windows by period and masks accounts", () => {
    const ordered = orderWindows([
      { ...win(1), id: "weekly", kind: "weekly" },
      { ...win(2), id: "five_hour" },
    ])
    expect(ordered.map((w) => w.id)).toEqual(["five_hour", "weekly"])
    expect(maskAccount("alice@example.com")).toBe("a•••@example.com")
    expect(maskAccount("Team")).toBe("Team")
  })
})
