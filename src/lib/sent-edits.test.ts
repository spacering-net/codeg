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
  transcriptHoldsEdit,
  type SentEdit,
} from "./sent-edits"

const prompt = (text: string, agentId?: string): MessageTurn => ({
  id: `turn-${agentId ?? text}`,
  role: "user",
  blocks: [{ type: "text", text }],
  timestamp: "2026-12-24T00:00:00Z",
  ...(agentId ? { agent_message_id: agentId } : {}),
})
const reply = (id: string): MessageTurn => ({
  id,
  role: "assistant",
  blocks: [{ type: "text", text: id }],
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
    replacedMessageId: "u-old",
    anchor: { agentMessageId: "u-1", text: "first" },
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

describe("transcriptHoldsEdit", () => {
  const edit = (over: Partial<SentEdit> = {}): SentEdit => {
    remember("e", over)
    return sentEditsOf(7)[0]
  }
  const kept = [prompt("first", "u-1"), reply("a")]

  it("does not when the transcript ends where the cut was made", () => {
    expect(transcriptHoldsEdit(kept, edit())).toBe(false)
    expect(transcriptHoldsEdit([], edit())).toBe(false)
  })

  it("does once the edited prompt follows the cut", () => {
    expect(
      transcriptHoldsEdit([...kept, prompt(" edited\n", "u-2")], edit())
    ).toBe(true)
  })

  it("does when it reads as the extension rewrote it", () => {
    const turns = [...kept, prompt("edited, politely", "u-2")]
    expect(transcriptHoldsEdit(turns, edit())).toBe(false)
    noteSentText("e", "edited, politely")
    noteSentText("not-an-edit", "edited, politely")
    resetSentEditsMemoryForTests() // The tab that sent it is gone.
    expect(sentEditsOf(7)).toHaveLength(1)
    expect(transcriptHoldsEdit(turns, sentEditsOf(7)[0])).toBe(true)
  })

  it("does not take a kept message that reads the same for the edit", () => {
    const same = edit({ anchor: { agentMessageId: "u-1", text: "edited" } })
    expect(transcriptHoldsEdit([prompt("edited", "u-1")], same)).toBe(false)
  })

  it("does not take the message the edit was to replace for the edit", () => {
    expect(
      transcriptHoldsEdit([...kept, prompt("edited", "u-old")], edit())
    ).toBe(false)
  })

  it("does not take a prompt sent after the edit for the edit", () => {
    // From this client or another one.
    const next = prompt("next", "u-3")
    expect(transcriptHoldsEdit([...kept, next], edit())).toBe(false)
    expect(
      transcriptHoldsEdit([...kept, prompt("edited", "u-2"), next], edit())
    ).toBe(true)
  })

  it("finds the cut by text where the message before it has no id", () => {
    const byText = edit({ anchor: { agentMessageId: null, text: "first" } })
    expect(transcriptHoldsEdit([prompt("first"), reply("a")], byText)).toBe(
      false
    )
    expect(
      transcriptHoldsEdit([prompt("first"), prompt("edited")], byText)
    ).toBe(true)
  })

  it("compares the newest prompt alone where the cut is not in sight", () => {
    const blind = edit({ anchor: null })
    expect(transcriptHoldsEdit([prompt("edited", "u-9")], blind)).toBe(true)
    expect(
      transcriptHoldsEdit([prompt("edited", "u-9"), prompt("last")], blind)
    ).toBe(false)
  })
})
