import { describe, expect, it } from "vitest"

import type { UsageLimitsSnapshot, UsageReport, UsageWindow } from "@/lib/types"
import {
  cachedLimitReset,
  limitResetFor,
  claudeLimitReset,
  codexLimitReset,
  looksLikeLimit,
} from "./limit-reset"

const NOW = Date.parse("2026-12-06T07:00:00Z") // 15:00 in Shanghai

describe("claudeLimitReset", () => {
  it("reads a time in the zone the line names", () => {
    const reset = claudeLimitReset(
      "You've hit your session limit · resets 5pm (Asia/Shanghai)",
      NOW
    )
    expect(reset).toEqual({
      resetsAt: Date.parse("2026-12-06T09:00:00Z"),
      window: "session",
    })
  })

  it("takes a time already past as tomorrow's", () => {
    const reset = claudeLimitReset(
      "You’ve hit your limit · resets 2:30pm (Asia/Shanghai)",
      NOW
    )
    expect(reset?.resetsAt).toBe(Date.parse("2026-12-07T06:30:00Z"))
    expect(reset?.window).toBeUndefined()
  })

  it("reads a dated reset and the legacy epoch form", () => {
    expect(
      claudeLimitReset(
        "You've hit your weekly limit · resets Dec 9, 8am (UTC)",
        NOW
      )
    ).toEqual({
      resetsAt: Date.parse("2026-12-09T08:00:00Z"),
      window: "weekly",
    })
    const epoch = Math.floor(NOW / 1000) + 3600
    expect(
      claudeLimitReset(`Claude AI usage limit reached|${epoch}`, NOW)
    ).toEqual({ resetsAt: epoch * 1000 })
  })

  it("ignores prose and unknown zones", () => {
    expect(claudeLimitReset("API Error: 500", NOW)).toBeNull()
    expect(
      claudeLimitReset("You've hit your limit · resets 5pm (Not/AZone)", NOW)
    ).toBeNull()
  })
})

describe("codexLimitReset", () => {
  it("reads today's time a minute late, and a dated one", () => {
    const now = new Date(2026, 11, 6, 15, 0).getTime()
    expect(
      codexLimitReset(
        "You've hit your usage limit. Upgrade to Pro, or try again at 3:52 PM.",
        now
      )
    ).toEqual({ resetsAt: new Date(2026, 11, 6, 15, 53).getTime() })
    expect(codexLimitReset("Try again at Dec 8th, 2026 9:05 AM.", now)).toEqual(
      { resetsAt: new Date(2026, 11, 8, 9, 6).getTime() }
    )
    expect(codexLimitReset("try again at 2:00 PM.", now)).toBeNull()
  })
})

function window(over: Partial<UsageWindow>): UsageWindow {
  return {
    id: "five_hour",
    kind: "session",
    label: "Session",
    scope_label: null,
    used_percent: 100,
    resets_at: "2026-12-06T09:00:00Z",
    duration_mins: 300,
    model_scope: [],
    ...over,
  }
}

function snapshot(windows: UsageWindow[], agents = ["claude_code"]) {
  const report: UsageReport = {
    id: "claude:1",
    source: "claude",
    provider_name: null,
    account_label: null,
    plan_label: null,
    agents,
    state: { kind: "available", windows, balances: [], reset_credits: null },
    checked_at: null,
    succeeded_at: null,
    live_at: null,
    refresh: "auto",
    retry_at: null,
    next_read_at: null,
    fetching: false,
    rejections: [],
  }
  return {
    generation: "g",
    revision: 1,
    settings: {
      enabled: true,
      interval_mins: 10,
      disabled_agents: [],
      status_bar: true,
    },
    reports: [report],
    agents: [],
  } satisfies UsageLimitsSnapshot
}

describe("cachedLimitReset", () => {
  it("takes the latest spent window of the agent's account", () => {
    const snap = snapshot([
      window({}),
      window({
        id: "weekly",
        kind: "weekly",
        resets_at: "2026-12-09T00:00:00Z",
      }),
      window({
        id: "weekly_model:opus",
        model_scope: ["opus"],
        resets_at: "2026-12-20T00:00:00Z",
      }),
      window({
        id: "weekly_surface:claude_code",
        resets_at: "2026-12-21T00:00:00Z",
      }),
    ])
    expect(cachedLimitReset(snap, "claude_code", NOW)).toEqual({
      resetsAt: Date.parse("2026-12-09T00:00:00Z"),
      window: "weekly",
    })
  })

  it("ignores windows not spent, past, or of another agent", () => {
    expect(
      cachedLimitReset(
        snapshot([window({ used_percent: 99 })]),
        "claude_code",
        NOW
      )
    ).toBeNull()
    expect(
      cachedLimitReset(
        snapshot([window({ resets_at: "2026-12-06T06:00:00Z" })]),
        "claude_code",
        NOW
      )
    ).toBeNull()
    expect(cachedLimitReset(snapshot([window({})]), "codex", NOW)).toBeNull()
  })
})

it("tells limit failures by their words", () => {
  expect(looksLikeLimit("You've hit your usage limit.")).toBe(true)
  expect(looksLikeLimit("Rate limit reached for requests")).toBe(true)
  expect(looksLikeLimit("stream disconnected before completion")).toBe(false)
})

describe("limitResetFor", () => {
  it("takes the rejection nearest the failure, scoped or not", () => {
    const snap = snapshot([])
    snap.reports[0].rejections = [
      {
        window_id: "five_hour",
        resets_at: "2026-12-06T09:00:00Z",
        conversation_id: 7,
        at: new Date(NOW - 50_000).toISOString(),
      },
      {
        window_id: "weekly_model:opus",
        resets_at: "2026-12-10T00:00:00Z",
        conversation_id: 7,
        at: new Date(NOW + 10_000).toISOString(),
      },
    ]
    expect(
      limitResetFor({
        message: "API Error: 429",
        agent: "claude_code",
        conversationId: 7,
        snapshot: snap,
        failedAt: NOW,
        now: NOW,
        codexClockIsLocal: true,
      })
    ).toEqual({
      resetsAt: Date.parse("2026-12-10T00:00:00Z"),
      window: "weekly",
    })
    // A rejection from another moment is another failure's.
    expect(
      limitResetFor({
        message: "API Error: 429",
        agent: "claude_code",
        conversationId: 7,
        snapshot: snap,
        failedAt: NOW + 5 * 60_000,
        now: NOW,
        codexClockIsLocal: true,
      })
    ).toBeNull()
  })

  it("takes only its own conversation's rejection", () => {
    const snap = snapshot([])
    snap.reports[0].rejections = [
      {
        conversation_id: 8,
        window_id: "weekly",
        resets_at: "2026-12-08T00:00:00Z",
        at: new Date(NOW).toISOString(),
      },
    ]
    expect(
      limitResetFor({
        message: "API Error: 429",
        agent: "claude_code",
        conversationId: 7,
        snapshot: snap,
        failedAt: NOW,
        now: NOW,
        codexClockIsLocal: true,
      })
    ).toBeNull()
  })

  it("never borrows a neighbour's reset once its own has passed", () => {
    const snap = snapshot([])
    snap.reports[0].rejections = [
      {
        window_id: "weekly_model:opus",
        resets_at: "2026-12-10T00:00:00Z",
        conversation_id: 7,
        at: new Date(NOW - 20_000).toISOString(),
      },
      {
        window_id: "five_hour",
        resets_at: "2026-12-06T08:00:00Z",
        conversation_id: 7,
        at: new Date(NOW).toISOString(),
      },
    ]
    const input = {
      message: "API Error: 429",
      agent: "claude_code",
      conversationId: 7,
      snapshot: snap,
      failedAt: NOW,
      codexClockIsLocal: true,
    }
    expect(limitResetFor({ ...input, now: NOW })?.window).toBe("session")
    expect(
      limitResetFor({ ...input, now: Date.parse("2026-12-06T08:30:00Z") })
    ).toBeNull()
    // Nor the cache's account-wide window.
    const cached = snapshot([
      window({
        id: "weekly",
        kind: "weekly",
        resets_at: "2026-12-09T00:00:00Z",
      }),
    ])
    cached.reports[0].rejections = snap.reports[0].rejections
    expect(
      limitResetFor({
        ...input,
        snapshot: cached,
        now: Date.parse("2026-12-06T08:30:00Z"),
      })
    ).toBeNull()
  })

  it("puts the failure's own words before any rejection", () => {
    const snap = snapshot([])
    snap.reports[0].rejections = [
      {
        window_id: "five_hour",
        resets_at: "2026-12-06T09:00:00Z",
        conversation_id: 7,
        at: new Date(NOW).toISOString(),
      },
    ]
    expect(
      limitResetFor({
        message: "You've hit your weekly limit · resets Dec 9, 8am (UTC)",
        agent: "claude_code",
        conversationId: 7,
        snapshot: snap,
        failedAt: NOW,
        now: NOW,
        codexClockIsLocal: true,
      })
    ).toEqual({
      resetsAt: Date.parse("2026-12-09T08:00:00Z"),
      window: "weekly",
    })
  })

  it("reads Codex's clock only where it is this machine's", () => {
    const now = new Date(2026, 11, 6, 15, 0).getTime()
    const input = {
      message: "You've hit your usage limit. Try again at 3:52 PM.",
      agent: "codex",
      conversationId: 7,
      snapshot: null,
      failedAt: now,
      now,
    }
    expect(limitResetFor({ ...input, codexClockIsLocal: true })).not.toBeNull()
    expect(limitResetFor({ ...input, codexClockIsLocal: false })).toBeNull()
  })
})
