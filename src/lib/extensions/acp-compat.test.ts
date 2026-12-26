import { describe, expect, it, vi } from "vitest"

import { isNoActiveTurnRejection, TurnBusyError } from "@/lib/turn-busy"
import type { FeedbackItem } from "@/lib/types"

import {
  admittedOrThrow,
  AlreadyContinuedError,
  deniedDraftBlocks,
  draftFromDisplayCopy,
  feedbackItemOrThrow,
  heldPromptOf,
  NO_ACTIVE_TURN_FEEDBACK_MESSAGE,
  permissionAnswerOrThrow,
  permissionRefusalOf,
  promptSendArgs,
  PermissionAnswerRefusedError,
  PromptDeniedError,
  readFeedbackOutcome,
  readPermissionSettlement,
  readPromptOutcome,
  settledOrThrow,
} from "./acp-compat"
import { deliverQueuedSteer } from "@/lib/queued-steer"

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

  it("tells a continue that came second from a busy turn and a refusal", () => {
    const second = readPromptOutcome({ kind: "alreadyContinued" })
    expect(second).toEqual({ kind: "alreadyContinued" })
    expect(() => admittedOrThrow(second)).toThrow(AlreadyContinuedError)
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

  it("hands a refused handle send's original back to the composer (CCR X3-3)", () => {
    const sent = [{ type: "text" as const, text: "fix PROJ-1 (rewritten)" }]
    const withOriginal = new PromptDeniedError({
      reason: "no tickets",
      extension: "acme.guard",
      original: {
        text: "fix it",
        blocks: [
          { type: "text", text: "fix it" },
          { type: "image", data: "AAAA", mime_type: "image/png" },
        ],
      },
    })
    expect(withOriginal.original?.text).toBe("fix it")
    expect(deniedDraftBlocks(withOriginal, sent)).toEqual([
      { type: "text", text: "fix it" },
      { type: "image", data: "AAAA", mime_type: "image/png" },
    ])

    // Any other refusal carries none: the blocks that were sent go back.
    const plain = new PromptDeniedError({ reason: "no tickets" })
    expect(plain.original).toBeNull()
    expect(deniedDraftBlocks(plain, sent)).toBe(sent)
  })

  it("tells a send stopped while it was admitted from a refusal", () => {
    const sent = [{ type: "text" as const, text: "fix it" }]
    const stopped = new PromptDeniedError({
      reason: "Stopped before it was sent",
      cancelled: true,
    })
    expect(stopped.cancelled).toBe(true)
    expect(stopped.extension).toBeNull()
    // The draft goes back like a refused one.
    expect(deniedDraftBlocks(stopped, sent)).toBe(sent)

    const refused = new PromptDeniedError({ reason: "no tickets" })
    expect(refused.cancelled).toBe(false)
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

// X3: the prompt-side callers (plan §7.3, §11.10 "every prompt source").
// With the switch off the backend only ever answers `admitted`, and a
// `rerouted` note without a handle — every entry point must then behave
// exactly as it did before extensions.
describe("prompt handles (X3)", () => {
  const blocks = [{ type: "text" as const, text: "fix PROJ-142" }]
  const rewritten = {
    text: "fix PROJ-142 (Jira: login fails)",
    blocks: [
      { type: "text" as const, text: "fix PROJ-142 (Jira: login fails)" },
    ],
  }

  function thrownBy(run: () => unknown): unknown {
    try {
      run()
    } catch (error) {
      return error
    }
    throw new Error("expected a throw")
  }

  it("keeps every changed entry point as before while extensions are off", async () => {
    // A rerouted note without a handle: the old NoActiveTurn rejection,
    // holding nothing — the composer and the dialog resend their own draft.
    const note = thrownBy(() =>
      feedbackItemOrThrow({ kind: "rerouted", handle: null, display })
    )
    expect(note).toBeInstanceOf(Error)
    expect((note as Error).message).toBe(NO_ACTIVE_TURN_FEEDBACK_MESSAGE)
    expect(isNoActiveTurnRejection(note)).toBe(true)
    expect(heldPromptOf(note)).toBeNull()

    // A send: the request is the one sends always made.
    const send = promptSendArgs(blocks, {
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-1",
    })
    expect(send.blocks).toBe(blocks)
    expect(send.options).toEqual({
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-1",
      rewind: null,
      promptHandle: null,
    })
    expect(promptSendArgs(blocks).options).toEqual({
      folderId: null,
      conversationId: null,
      clientMessageId: null,
      rewind: null,
      promptHandle: null,
    })

    // A queued steer whose turn ended: prioritized, nothing held.
    const prioritize = vi.fn()
    const hold = vi.fn()
    expect(
      await deliverQueuedSteer(
        async () => {
          throw note
        },
        prioritize,
        hold
      )
    ).toBe(false)
    expect(hold).not.toHaveBeenCalled()
    expect(prioritize).toHaveBeenCalledWith()

    // Errors of every other kind hold nothing either.
    expect(heldPromptOf(new TurnBusyError())).toBeNull()
    expect(heldPromptOf("no active turn")).toBeNull()
    expect(heldPromptOf(null)).toBeNull()
  })

  it("carries the held prompt of a rerouted send and note", async () => {
    const sent = thrownBy(() =>
      admittedOrThrow({ kind: "rerouted", handle: "ph-1", display: rewritten })
    )
    // Still the busy rejection for a caller that does not take handles.
    expect(sent).toBeInstanceOf(TurnBusyError)
    expect(heldPromptOf(sent)).toEqual({ handle: "ph-1", display: rewritten })

    const note = thrownBy(() =>
      feedbackItemOrThrow({
        kind: "rerouted",
        handle: "ph-2",
        display: rewritten,
      })
    )
    expect(isNoActiveTurnRejection(note)).toBe(true)
    expect(heldPromptOf(note)).toEqual({ handle: "ph-2", display: rewritten })

    // The queued steer takes the held prompt before it is prioritized.
    const order: string[] = []
    await deliverQueuedSteer(
      async () => {
        throw note
      },
      () => order.push("prioritize"),
      (held) => order.push(`hold ${held.handle}`)
    )
    expect(order).toEqual(["hold ph-2", "prioritize"])

    // A refusal whose reason happens to say "no active turn" is still a
    // refusal: rethrown, nothing held, the row not reprioritized.
    const refusal = thrownBy(() =>
      feedbackItemOrThrow({
        kind: "denied",
        reason: "no active turn may touch the release branch",
      })
    )
    const reprioritize = vi.fn()
    await expect(
      deliverQueuedSteer(async () => {
        throw refusal
      }, reprioritize)
    ).rejects.toBe(refusal)
    expect(reprioritize).not.toHaveBeenCalled()

    // The queue row shows the approved display copy.
    expect(draftFromDisplayCopy(rewritten)).toEqual({
      blocks: rewritten.blocks,
      displayText: rewritten.text,
    })
    expect(draftFromDisplayCopy({ text: "only text", blocks: [] })).toEqual({
      blocks: [{ type: "text", text: "only text" }],
      displayText: "only text",
    })
  })

  it("sends a handle without blocks, and never with an edited message's rewind", () => {
    const held = promptSendArgs(blocks, {
      conversationId: 12,
      clientMessageId: "optimistic-2",
      promptHandle: "ph-1",
    })
    expect(held.blocks).toEqual([])
    expect(held.options.promptHandle).toBe("ph-1")
    expect(held.options.rewind).toBeNull()

    // An edit and resend is new content: admitted afresh, with its blocks.
    const rewind = { itemId: "msg-7", text: "old text" }
    const edited = promptSendArgs(blocks, {
      conversationId: 12,
      clientMessageId: "optimistic-3",
      rewind,
      promptHandle: "ph-1",
    })
    expect(edited.blocks).toBe(blocks)
    expect(edited.options.rewind).toEqual(rewind)
    expect(edited.options.promptHandle).toBeNull()
  })

  it("keeps a mirrored permission card and says why its answer was refused", () => {
    // `personalAgentRespondPermission` rejects with this on `invalidState`:
    // the card is not cleared, and its reason goes under it (deltas D52).
    const refused = thrownBy(() =>
      permissionAnswerOrThrow({
        kind: "invalidState",
        reason: "the extension may not answer this one",
      })
    )
    expect(permissionRefusalOf(refused)).toBe(
      "the extension may not answer this one"
    )
    // Every other failure is reported as before, without the line.
    expect(permissionRefusalOf(new Error("network down"))).toBeNull()
    expect(permissionRefusalOf("boom")).toBeNull()
  })
})
