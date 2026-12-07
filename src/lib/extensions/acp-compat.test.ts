import { describe, expect, it } from "vitest"

import { isNoActiveTurnRejection, TurnBusyError } from "@/lib/turn-busy"
import type { FeedbackItem } from "@/lib/types"

import {
  admittedOrThrow,
  feedbackItemOrThrow,
  permissionAnswerOrThrow,
  PermissionAnswerRefusedError,
  PromptDeniedError,
  readFeedbackOutcome,
  readPermissionSettlement,
  readPromptOutcome,
  settledOrThrow,
} from "./acp-compat"

const item: FeedbackItem = {
  id: "6a0e",
  text: "use UserService",
  created_at: "2026-12-07T08:00:00Z",
  status: "pending",
}

const display = { text: "use UserService", blocks: [] }

describe("prompt outcome", () => {
  it("reads null from an older backend as admitted", () => {
    expect(readPromptOutcome(null)).toEqual({
      kind: "admitted",
      conversationId: null,
    })
    expect(readPromptOutcome(undefined).kind).toBe("admitted")
  })

  it("keeps admitted, rerouted and denied as they came", () => {
    expect(readPromptOutcome({ kind: "admitted", conversationId: 12 })).toEqual(
      { kind: "admitted", conversationId: 12 }
    )
    const rerouted = { kind: "rerouted", handle: "ph-1", display }
    expect(readPromptOutcome(rerouted)).toEqual(rerouted)
    const denied = { kind: "denied", reason: "no", extension: "acme.guard" }
    expect(readPromptOutcome(denied)).toEqual(denied)
  })

  it("resolves an admitted send exactly as before", () => {
    expect(() =>
      admittedOrThrow({ kind: "admitted", conversationId: 3 })
    ).not.toThrow()
  })

  it("rejects a denied send with the extension's reason", () => {
    let thrown: unknown
    try {
      admittedOrThrow({
        kind: "denied",
        reason: "blocked by policy",
        extension: "acme.guard",
      })
    } catch (error) {
      thrown = error
    }
    expect(thrown).toBeInstanceOf(PromptDeniedError)
    expect((thrown as PromptDeniedError).message).toBe("blocked by policy")
    expect((thrown as PromptDeniedError).extension).toBe("acme.guard")
  })

  it("rejects a rerouted send as a busy turn, so the draft is queued", () => {
    expect(() =>
      admittedOrThrow({ kind: "rerouted", handle: "ph-1", display })
    ).toThrow(TurnBusyError)
  })
})

describe("feedback outcome", () => {
  it("returns the submitted item unchanged", () => {
    const outcome = readFeedbackOutcome({ kind: "submitted", item })
    expect(feedbackItemOrThrow(outcome)).toEqual(item)
  })

  it("reads a bare FeedbackItem from an older backend as submitted", () => {
    expect(feedbackItemOrThrow(readFeedbackOutcome(item))).toEqual(item)
  })

  it("rejects a rerouted note with the old no-active-turn error", () => {
    let thrown: unknown
    try {
      feedbackItemOrThrow(
        readFeedbackOutcome({ kind: "rerouted", handle: null, display })
      )
    } catch (error) {
      thrown = error
    }
    expect(isNoActiveTurnRejection(thrown)).toBe(true)
  })

  it("rejects a denied note with the reason, not as no-active-turn", () => {
    let thrown: unknown
    try {
      feedbackItemOrThrow(
        readFeedbackOutcome({ kind: "denied", reason: "not now" })
      )
    } catch (error) {
      thrown = error
    }
    expect(thrown).toBeInstanceOf(PromptDeniedError)
    expect(isNoActiveTurnRejection(thrown)).toBe(false)
  })
})

describe("permission settlement", () => {
  it("reads null from an older backend as settled", () => {
    expect(readPermissionSettlement(null)).toEqual({ kind: "settled" })
  })

  it("lets settled and notFound through", () => {
    expect(
      settledOrThrow(readPermissionSettlement({ kind: "settled" }))
    ).toEqual({ kind: "settled" })
    expect(
      settledOrThrow(readPermissionSettlement({ kind: "notFound" }))
    ).toEqual({ kind: "notFound" })
  })

  it("rejects invalidState with its reason", () => {
    const settlement = readPermissionSettlement({
      kind: "invalidState",
      reason: "its switch is off",
    })
    expect(() => settledOrThrow(settlement)).toThrow(
      PermissionAnswerRefusedError
    )
    expect(() => settledOrThrow(settlement)).toThrow("its switch is off")
  })

  it("answers null, the old commands' value, when the card may go", () => {
    expect(permissionAnswerOrThrow({ kind: "settled" })).toBeNull()
    expect(permissionAnswerOrThrow({ kind: "notFound" })).toBeNull()
    expect(() =>
      permissionAnswerOrThrow({ kind: "invalidState", reason: "no" })
    ).toThrow(PermissionAnswerRefusedError)
  })
})
