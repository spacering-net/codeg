import { describe, expect, it } from "vitest"
import {
  extractCurrentSelectorPrefs,
  findAutoHandoffFailure,
  formatResetTime,
} from "./auto-handoff"
import type { SessionConfigOptionInfo, SessionFailureRecord } from "@/lib/types"

function failure(
  overrides: Partial<SessionFailureRecord> = {}
): SessionFailureRecord {
  return {
    id: "f-1",
    revision: 1,
    category: "limit",
    severity: "error",
    title: "5-hour usage limit reached",
    resolved: false,
    ...overrides,
  }
}

describe("findAutoHandoffFailure", () => {
  it("picks the newest unresolved terminal limit or access failure", () => {
    const picked = findAutoHandoffFailure([
      failure({ id: "old", revision: 1, resolved: true }),
      failure({ id: "warn", revision: 2, severity: "warning" }),
      failure({
        id: "active",
        revision: 3,
        category: "limit",
        severity: "error",
        title: "Usage limit reached",
      }),
    ])
    expect(picked).toEqual({
      key: "failure:active:3",
      category: "limit",
      severity: "error",
      message: "Usage limit reached",
    })
  })

  it("ignores warnings, dismissed entries, and user cancellations", () => {
    expect(
      findAutoHandoffFailure([
        failure({ id: "w", severity: "warning" }),
        failure({ id: "d", dismissed: true }),
        failure({
          id: "c",
          category: "limit",
          title: "Turn cancelled by user",
        }),
      ])
    ).toBeNull()
  })

  it("falls back to non-AIR plain connection errors when they indicate quota exhaustion", () => {
    const picked = findAutoHandoffFailure(
      [],
      "HTTP 429: You have reached your usage limit",
      "error",
      "sess-9"
    )
    expect(picked).toEqual({
      key: "error:sess-9:HTTP 429: You have reached your usage limit",
      category: null,
      severity: "error",
      message: "HTTP 429: You have reached your usage limit",
    })

    expect(
      findAutoHandoffFailure([], "Connection timed out", "error", "sess-9")
    ).toBeNull()
    expect(
      findAutoHandoffFailure([], "HTTP 429 retrying", "warning", "sess-9")
    ).toBeNull()
  })
})

describe("extractCurrentSelectorPrefs", () => {
  it("captures active mode, select options, and boolean options", () => {
    const options: SessionConfigOptionInfo[] = [
      {
        id: "model",
        name: "Model",
        kind: {
          type: "select",
          current_value: "claude-opus-4-6",
          options: [],
          groups: [],
        },
      },
      {
        id: "reasoning_effort",
        name: "Effort",
        kind: {
          type: "select",
          current_value: "high",
          options: [],
          groups: [],
        },
      },
      {
        id: "auto_approve",
        name: "Auto-approve",
        kind: {
          type: "boolean",
          current_value: true,
        },
      },
    ]

    expect(
      extractCurrentSelectorPrefs(
        { current_mode_id: "code", available_modes: [] },
        options
      )
    ).toEqual({
      modeId: "code",
      configValues: {
        model: "claude-opus-4-6",
        reasoning_effort: "high",
        auto_approve: "true",
      },
    })
  })
})

describe("formatResetTime", () => {
  it("formats near-term countdowns clearly", () => {
    const now = 1_700_000_000_000
    expect(formatResetTime(1_700_000_000 + 30, now)).toBe("in 1m")
    expect(formatResetTime(1_700_000_000 + 15 * 60, now)).toBe("in 15m")
    expect(formatResetTime(1_700_000_000 + 150 * 60, now)).toBe("in 2h 30m")
    expect(formatResetTime(null, now)).toBeNull()
  })
})
