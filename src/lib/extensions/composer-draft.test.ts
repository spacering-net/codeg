import { afterEach, describe, expect, it, vi } from "vitest"

import {
  __resetComposerDraftForTests,
  requestComposerDraft,
  subscribeComposerDraft,
} from "./composer-draft"

afterEach(() => {
  __resetComposerDraftForTests()
})

describe("requestComposerDraft", () => {
  it("is dropped when no composer takes it", () => {
    expect(requestComposerDraft({ kind: "active" }, "hello")).toBe(false)
  })

  it("asks the newest composer first and stops at the one that takes it", () => {
    const older = vi.fn(() => true)
    const newer = vi.fn(() => true)
    subscribeComposerDraft(older)
    subscribeComposerDraft(newer)
    expect(
      requestComposerDraft(
        { kind: "conversation", conversationId: 7 },
        "x",
        "acme.board"
      )
    ).toBe(true)
    expect(newer).toHaveBeenCalledWith({
      target: { kind: "conversation", conversationId: 7 },
      text: "x",
      source: "acme.board",
    })
    expect(older).not.toHaveBeenCalled()
  })

  it("passes over composers that decline, and over one that throws", () => {
    const taker = vi.fn(() => true)
    subscribeComposerDraft(taker)
    subscribeComposerDraft(() => false)
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    subscribeComposerDraft(() => {
      throw new Error("boom")
    })
    expect(requestComposerDraft({ kind: "active" }, "y")).toBe(true)
    expect(taker).toHaveBeenCalledTimes(1)
    error.mockRestore()
  })

  it("stops asking a composer once it unsubscribed", () => {
    const listener = vi.fn(() => true)
    const off = subscribeComposerDraft(listener)
    off()
    expect(requestComposerDraft({ kind: "active" }, "z")).toBe(false)
    expect(listener).not.toHaveBeenCalled()
  })
})
