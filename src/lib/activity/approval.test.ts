import { describe, expect, it } from "vitest"

import type { ToolApprovalInfo } from "@/lib/types"
import {
  approvalFromInfo,
  approvalFromItem,
  EMPTY_TOOL_APPROVALS,
  mergeToolApprovals,
} from "./approval"

function info(
  toolCallId: string,
  optionKind: string,
  decidedAt = "2026-10-22T09:00:00Z"
): ToolApprovalInfo {
  return {
    tool_call_id: toolCallId,
    option_kind: optionKind,
    option_name: "Allow",
    origin: "user",
    decided_at: decidedAt,
  }
}

describe("approvalFromItem", () => {
  it("reads the transcript item's answered approval", () => {
    expect(
      approvalFromItem({
        request_id: "r1",
        option_id: "allow-always",
        label: "Always Allow",
        intent: { action: "allow", scope: "always" },
        origin: { type: "chat_channel" },
        at: "2026-10-22T09:41:12Z",
      })
    ).toEqual({
      decision: "allowAlways",
      optionName: "Always Allow",
      origin: "chat_channel",
      decidedAt: "2026-10-22T09:41:12Z",
    })
  })

  it("reads an allow for this call only as once, anything wider as always", () => {
    const allow = (scope: "once" | "turn" | "session" | "always") =>
      approvalFromItem({ request_id: "r", intent: { action: "allow", scope } })
        ?.decision
    expect(allow("once")).toBe("allowOnce")
    expect(allow("turn")).toBe("allowAlways")
    expect(allow("session")).toBe("allowAlways")
  })

  it("tells a decision of the agent's own reviewer from the user's", () => {
    expect(
      approvalFromItem({
        request_id: "review:call-1",
        label: "Risk: low",
        intent: { action: "allow", scope: "once" },
        origin: { type: "auto_review" },
      })
    ).toMatchObject({
      decision: "allowOnce",
      optionName: "Risk: low",
      origin: "auto_review",
    })
  })

  it("folds every rejection into one decision", () => {
    expect(
      approvalFromItem({
        request_id: "r",
        intent: { action: "reject", scope: "always" },
      })?.decision
    ).toBe("rejected")
  })

  it("reads one nobody answered in time as a rejection", () => {
    const unattended = approvalFromItem({
      request_id: "r",
      origin: { type: "unattended" },
      at: "2026-12-31T09:41:12Z",
    })
    expect(unattended).toMatchObject({
      decision: "rejected",
      optionName: null,
      origin: "unattended",
    })
    // The user's own decline picks no option either, and says nothing here.
    const declined = { request_id: "r", origin: { type: "user" as const } }
    expect(approvalFromItem(declined)).toBeNull()
  })

  it("draws nothing for a missing or unanswered approval", () => {
    expect(approvalFromItem(null)).toBeNull()
    expect(approvalFromItem(undefined)).toBeNull()
    expect(approvalFromItem({ request_id: "r" })).toBeNull()
  })

  it("keeps one object per record", () => {
    const record = {
      request_id: "r",
      intent: { action: "allow" as const, scope: "once" as const },
    }
    expect(approvalFromItem(record)).toBe(approvalFromItem(record))
  })
})

describe("approvalFromInfo", () => {
  it("keeps one object per record, so rows keep their props", () => {
    const record = info("tc-1", "allow_once")
    const approval = approvalFromInfo(record)
    expect(approval?.decision).toBe("allowOnce")
    expect(approvalFromInfo(record)).toBe(approval)
  })
})

describe("mergeToolApprovals", () => {
  it("keeps one record per call, the later decision winning", () => {
    const first = info("tc-1", "allow_once", "2026-10-22T09:00:00Z")
    const later = info("tc-1", "reject_once", "2026-10-22T09:05:00Z")
    const other = info("tc-2", "allow_always")
    const merged = mergeToolApprovals(EMPTY_TOOL_APPROVALS, [
      first,
      other,
      later,
    ])
    expect(merged).toEqual({ "tc-1": later, "tc-2": other })
    // An older record arriving afterwards cannot walk it back.
    expect(mergeToolApprovals(merged, [first])).toBe(merged)
  })

  it("returns the map itself when nothing changes", () => {
    const record = info("tc-1", "allow_once")
    const merged = mergeToolApprovals(EMPTY_TOOL_APPROVALS, [record])
    expect(mergeToolApprovals(merged, [record])).toBe(merged)
    expect(mergeToolApprovals(merged, [])).toBe(merged)
    expect(mergeToolApprovals(merged, undefined)).toBe(merged)
  })
})
