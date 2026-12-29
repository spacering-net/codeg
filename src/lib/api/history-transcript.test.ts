import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))

import {
  getConversationTranscript,
  getConversationTranscriptItems,
  getConversationTranscriptOutline,
  getConversationTranscriptPage,
  getSessionTranscript,
  getSessionTranscriptItems,
} from "./history-transcript"

const boundary = {
  id: "s2:move:2",
  status: "completed",
  type: "segment_boundary",
  from_instance: "claude_code@b",
  to_instance: "claude_code@c",
  method: "fresh_with_handoff",
  reason: "manual",
}

describe("history transcript api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
  })

  it("loads a conversation's history", async () => {
    mocks.call.mockResolvedValue({ seq: 9, items: [boundary], session: {} })
    const snapshot = await getConversationTranscript(42)
    expect(snapshot.seq).toBe(9)
    expect(snapshot.items?.map((item) => item.id)).toEqual(["s2:move:2"])
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_history_transcript",
      { conversationId: 42 },
      undefined
    )
  })

  it("fails on a snapshot it can't read", async () => {
    mocks.call.mockResolvedValue({ items: [] })
    await expect(getConversationTranscript(42)).rejects.toThrow()
  })

  it("pages before a cursor, the backend's page size by default", async () => {
    mocks.call.mockResolvedValue({ seq: 9, turns: [] })
    const cursor = { before: 8, prefix_hash: "abc" }
    const page = await getConversationTranscriptPage(42, cursor)
    expect(page.seq).toBe(9)
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_history_transcript_page",
      { conversationId: 42, cursor, limit: null }
    )
    await getConversationTranscriptPage(42, cursor, 20)
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_history_transcript_page",
      { conversationId: 42, cursor, limit: 20 }
    )
  })

  it("fails on a page it can't read", async () => {
    mocks.call.mockResolvedValue(null)
    await expect(
      getConversationTranscriptPage(42, { before: 1, prefix_hash: "x" })
    ).rejects.toThrow()
  })

  it("loads the outline before a cursor", async () => {
    mocks.call.mockResolvedValue({ seq: 9, items: [boundary] })
    const cursor = { before: 8, prefix_hash: "abc", user_messages: 5 }
    const outline = await getConversationTranscriptOutline(42, cursor)
    expect(outline.items?.map((item) => item.id)).toEqual(["s2:move:2"])
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_history_transcript_outline",
      { conversationId: 42, cursor }
    )
    mocks.call.mockResolvedValue(null)
    await expect(getConversationTranscriptOutline(42, cursor)).rejects.toThrow()
  })

  it("reads items by id, of a conversation or a native session", async () => {
    mocks.call.mockResolvedValue({ items: [boundary], rest: ["s0:x"] })
    const ids = ["s2:move:2", "s0:x"]
    const answer = await getConversationTranscriptItems(42, ids)
    expect(answer.items?.map((item) => item.id)).toEqual(["s2:move:2"])
    expect(answer.rest).toEqual(["s0:x"])
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_history_transcript_items",
      { conversationId: 42, itemIds: ids }
    )
    await getSessionTranscriptItems("grok", "child-1", undefined, ids)
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_history_session_transcript_items",
      { agentType: "grok", sessionId: "child-1", instance: null, itemIds: ids }
    )
    mocks.call.mockResolvedValue(null)
    await expect(getConversationTranscriptItems(42, ids)).rejects.toThrow()
  })

  it("loads one native session's history, the default instance by default", async () => {
    mocks.call.mockResolvedValue({ seq: 3, session: {} })
    const snapshot = await getSessionTranscript("grok", "child-1")
    expect(snapshot.seq).toBe(3)
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_history_session_transcript",
      { agentType: "grok", sessionId: "child-1", instance: null }
    )
    await getSessionTranscript("claude_code", "sub-1", "claude_code@work")
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_history_session_transcript",
      {
        agentType: "claude_code",
        sessionId: "sub-1",
        instance: "claude_code@work",
      }
    )
  })
})
