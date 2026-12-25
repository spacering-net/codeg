import { beforeEach, describe, expect, it, vi } from "vitest"

import type { MessageTurn } from "@/lib/types"

const remote = vi.hoisted(() => ({ id: null as number | null }))
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  getActiveRemoteConnectionId: () => remote.id,
}))

import {
  forgetSentEdit,
  noteSentText,
  rememberSentEdit,
  resetSentEditsMemoryForTests,
  sentEditsOf,
  takeSentEdit,
  historyHoldsEdit,
  type SentEdit,
} from "./sent-edits"

const prompt = (text: string, id = `item-${text}`): MessageTurn => ({
  id,
  role: "user",
  blocks: [{ type: "text", text }],
  timestamp: "2026-12-24T00:00:00Z",
})

function remember(id: string, over: Partial<SentEdit> = {}) {
  rememberSentEdit({
    id,
    conversationId: 7,
    blocks: [
      { type: "text", text: "edited" },
      { type: "image", data: "AAAA", mime_type: "image/png", uri: null },
    ],
    replacedItemId: "u-old",
    anchor: { itemId: "u-1", text: "first" },
    ...over,
  })
}

beforeEach(() => {
  localStorage.clear()
  resetSentEditsMemoryForTests()
  remote.id = null
})

describe("sent edits", () => {
  it("survive a restart, images included", () => {
    remember("e1")
    resetSentEditsMemoryForTests()
    expect(sentEditsOf(7)).toHaveLength(1)
    expect(takeSentEdit("e1")?.blocks).toHaveLength(2)
    expect(sentEditsOf(7)).toEqual([])
  })

  it("are stored as text when their images are too large", () => {
    const text = { type: "text" as const, text: "edited" }
    remember("e1", {
      blocks: [
        text,
        {
          type: "image",
          data: "A".repeat(2_000_000),
          mime_type: "image/png",
          uri: null,
        },
      ],
    })
    expect(sentEditsOf(7)[0]?.blocks).toHaveLength(2)
    resetSentEditsMemoryForTests()
    expect(sentEditsOf(7)[0]?.blocks).toEqual([text])
  })

  it("belong to one conversation of one backend", () => {
    remember("e1")
    expect(sentEditsOf(8)).toEqual([])
    remote.id = 3
    expect(sentEditsOf(7)).toEqual([])
  })

  it("are handed back by one window only", () => {
    remember("e1")
    localStorage.clear() // Another window took it.
    expect(takeSentEdit("e1")).toBeNull()
  })

  it("are kept in memory when storage refuses them", () => {
    const setItem = vi
      .spyOn(Storage.prototype, "setItem")
      .mockImplementation(() => {
        throw new Error("quota")
      })
    remember("e1")
    setItem.mockRestore()
    expect(sentEditsOf(7)).toHaveLength(1)
    forgetSentEdit("e1")
    expect(sentEditsOf(7)).toEqual([])
  })
})

describe("historyHoldsEdit", () => {
  const edit = (over: Partial<SentEdit> = {}): SentEdit => {
    remember("e", over)
    return sentEditsOf(7)[0]
  }
  const kept = [prompt("first", "u-1")]

  it("does not when the history ends where the cut was made", () => {
    expect(historyHoldsEdit(kept, edit())).toBe(false)
    expect(historyHoldsEdit([], edit())).toBe(false)
  })

  it("does once the edited prompt follows the cut", () => {
    expect(
      historyHoldsEdit([...kept, prompt(" edited\n", "u-2")], edit())
    ).toBe(true)
  })

  it("does when it reads as the extension rewrote it", () => {
    const turns = [...kept, prompt("edited, politely", "u-2")]
    expect(historyHoldsEdit(turns, edit())).toBe(false)
    noteSentText("e", "edited, politely")
    noteSentText("not-an-edit", "edited, politely")
    resetSentEditsMemoryForTests() // The tab that sent it is gone.
    expect(sentEditsOf(7)).toHaveLength(1)
    expect(historyHoldsEdit(turns, sentEditsOf(7)[0])).toBe(true)
  })

  it("does not take a kept message that reads the same for the edit", () => {
    const same = edit({ anchor: { itemId: "u-1", text: "edited" } })
    expect(historyHoldsEdit([prompt("edited", "u-1")], same)).toBe(false)
  })

  it("does not take the message the edit was to replace for the edit", () => {
    expect(historyHoldsEdit([...kept, prompt("edited", "u-old")], edit())).toBe(
      false
    )
  })

  it("does not take a prompt sent after the edit for the edit", () => {
    // From this client or another one.
    const next = prompt("next", "u-3")
    expect(historyHoldsEdit([...kept, next], edit())).toBe(false)
    expect(
      historyHoldsEdit([...kept, prompt("edited", "u-2"), next], edit())
    ).toBe(true)
  })

  it("finds the cut by text where the history names it otherwise", () => {
    const live = edit({ anchor: { itemId: "live:1", text: "first" } })
    expect(historyHoldsEdit(kept, live)).toBe(false)
    expect(historyHoldsEdit([...kept, prompt("edited")], live)).toBe(true)
  })

  it("compares the newest prompt alone where the cut is not in sight", () => {
    const blind = edit({ anchor: null })
    expect(historyHoldsEdit([prompt("edited", "u-9")], blind)).toBe(true)
    expect(
      historyHoldsEdit([prompt("edited", "u-9"), prompt("last")], blind)
    ).toBe(false)
  })
})
