import { describe, expect, it } from "vitest"

import {
  conversationOutcome,
  conversationStatusLabel,
  withStatus,
} from "./conversation-outcome"
import type { DbConversationSummary } from "./types"

const CUT_OFF_AT = "2026-12-28T00:00:00Z"

describe("conversationOutcome", () => {
  it("tells the three ends of a cancelled turn apart", () => {
    const status = "cancelled"
    expect(conversationOutcome({ status, turn_failed: true })).toBe("failed")
    expect(conversationOutcome({ status, cut_off_at: CUT_OFF_AT })).toBe(
      "interrupted"
    )
    expect(conversationOutcome({ status })).toBe("stopped")
    expect(
      conversationOutcome({ status, turn_failed: false, cut_off_at: null })
    ).toBe("stopped")
  })

  it("reads a failed turn that also lost its background work as failed", () => {
    expect(
      conversationOutcome({
        status: "cancelled",
        turn_failed: true,
        cut_off_at: CUT_OFF_AT,
      })
    ).toBe("failed")
  })

  it("goes by the status alone when the turn runs or ended well", () => {
    const told = { turn_failed: true, cut_off_at: CUT_OFF_AT }
    expect(conversationOutcome({ status: "in_progress", ...told })).toBe(
      "running"
    )
    for (const status of ["pending_review", "completed"])
      expect(conversationOutcome({ status, ...told })).toBe("finished")
  })
})

describe("withStatus", () => {
  it("forgets that the last turn failed once the status moves on", () => {
    const failed = {
      status: "cancelled",
      turn_failed: true,
    } as DbConversationSummary
    // The event behind the row that told it.
    expect(withStatus(failed, "cancelled")).toBe(failed)
    const next = withStatus(failed, "in_progress")
    expect(conversationOutcome(withStatus(next, "cancelled"))).toBe("stopped")
  })
})

describe("conversationStatusLabel", () => {
  const label = (row: Parameters<typeof conversationOutcome>[0]) =>
    conversationStatusLabel(row, (key) => `word:${key}`)

  it("names each end of a cancelled turn, and other statuses as they are", () => {
    const status = "cancelled"
    expect(label({ status, turn_failed: true })).toBe("word:failed")
    expect(label({ status, cut_off_at: CUT_OFF_AT })).toBe("word:interrupted")
    expect(label({ status })).toBe("word:cancelled")
    for (const other of ["in_progress", "pending_review", "completed"])
      expect(label({ status: other, turn_failed: true })).toBe(`word:${other}`)
  })

  it("shows a status it doesn't know as it came", () => {
    expect(label({ status: "future" })).toBe("future")
  })
})
