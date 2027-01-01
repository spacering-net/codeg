import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  subscribe: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: mocks.subscribe,
}))

import {
  AGENT_EVENT_CHANNEL,
  getTranscriptItems,
  getTranscriptOutline,
  getTranscriptPage,
  getTranscriptSnapshot,
  isStaleTranscriptCursor,
  listPendingQuestions,
  respondToRequest,
  subscribeAgentEvents,
} from "./transcript"

const item = {
  id: "item-1",
  status: "completed",
  type: "assistant_text",
  text: "hi",
}

/** Let the subscription's promise settle. */
async function settle() {
  await Promise.resolve()
  await Promise.resolve()
}

describe("transcript api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
    mocks.subscribe.mockReset()
  })

  it("loads the snapshot", async () => {
    mocks.call.mockResolvedValue({ seq: 3, items: [item], session: {} })
    const snapshot = await getTranscriptSnapshot("conn-1")
    expect(snapshot.seq).toBe(3)
    expect(snapshot.items?.map((it) => it.id)).toEqual(["item-1"])
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_transcript_snapshot",
      { connectionId: "conn-1" },
      undefined
    )
  })

  it("asks for what changed since, beside the call's own options", async () => {
    const changes = { at: [4], items: 5, turns: 2 }
    mocks.call.mockResolvedValue({ seq: 9, items: [item], changes })
    const since = { seq: 3, older: { before: 1, prefix_hash: "abc" } }
    const snapshot = await getTranscriptSnapshot("conn-1", {
      untilAnswered: true,
      since,
    })
    expect(snapshot.changes).toEqual(changes)
    expect(mocks.call).toHaveBeenCalledWith(
      "conversation_transcript_snapshot",
      { connectionId: "conn-1", since },
      { untilAnswered: true }
    )
  })

  it("fails on a snapshot it can't read", async () => {
    mocks.call.mockResolvedValue({ items: [] })
    await expect(getTranscriptSnapshot("conn-1")).rejects.toThrow()
  })

  it("pages before a cursor, the backend's page size by default", async () => {
    mocks.call.mockResolvedValue({ seq: 3, turns: [] })
    const cursor = { before: 1, prefix_hash: "abc" }
    const page = await getTranscriptPage("conn-1", cursor)
    expect(page.seq).toBe(3)
    expect(mocks.call).toHaveBeenCalledWith("conversation_transcript_page", {
      connectionId: "conn-1",
      cursor,
      limit: null,
    })
    await getTranscriptPage("conn-1", cursor, 20)
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_transcript_page",
      { connectionId: "conn-1", cursor, limit: 20 }
    )
  })

  it("loads the outline before a cursor", async () => {
    mocks.call.mockResolvedValue({ seq: 3, items: [item] })
    const cursor = { before: 1, prefix_hash: "abc", user_messages: 1 }
    const outline = await getTranscriptOutline("conn-1", cursor)
    expect(outline.items?.map((it) => it.id)).toEqual(["item-1"])
    expect(mocks.call).toHaveBeenCalledWith("conversation_transcript_outline", {
      connectionId: "conn-1",
      cursor,
    })
    mocks.call.mockResolvedValue(null)
    await expect(getTranscriptOutline("conn-1", cursor)).rejects.toThrow()
  })

  it("tells a stale cursor apart", () => {
    const stale = {
      code: "invalid_input",
      message: "the transcript changed before turn 1; reload the snapshot",
      i18n_key: "transcript.staleCursor",
    }
    const other = { code: "not_found", message: "connection c has ended" }
    expect(isStaleTranscriptCursor(stale)).toBe(true)
    expect(isStaleTranscriptCursor(other)).toBe(false)
  })

  it("reads items by id, and says which are to be asked for again", async () => {
    mocks.call.mockResolvedValueOnce({ items: [item], rest: ["item-2"] })
    const answer = await getTranscriptItems("conn-1", ["item-1", "item-2"])
    expect(answer.items?.map((it) => it.id)).toEqual(["item-1"])
    expect(answer.rest).toEqual(["item-2"])
    expect(mocks.call).toHaveBeenCalledWith("conversation_transcript_items", {
      connectionId: "conn-1",
      itemIds: ["item-1", "item-2"],
    })
    mocks.call.mockResolvedValueOnce(null)
    await expect(getTranscriptItems("conn-1", ["item-1"])).rejects.toThrow()
  })

  it("answers a request", async () => {
    mocks.call.mockResolvedValue("already_resolved")
    const answer = { type: "option" as const, option_id: "allow" }
    const outcome = await respondToRequest("conn-1", "req-1", answer)
    expect(outcome).toBe("already_resolved")
    expect(mocks.call).toHaveBeenCalledWith("conversation_request_respond", {
      connectionId: "conn-1",
      requestId: "req-1",
      answer,
    })
  })

  it("lists the questions a conversation still asks", async () => {
    const question = {
      request_id: "cq-1",
      response_route: "message",
      outlives_turn: true,
      type: "question",
      questions: [],
    }
    mocks.call.mockResolvedValue([question, null])
    expect(await listPendingQuestions(7)).toMatchObject([
      { request_id: "cq-1", type: "question" },
    ])
    expect(mocks.call).toHaveBeenCalledWith("list_pending_questions", {
      conversationId: 7,
    })
  })

  it("hands on the agent events it can read, until unsubscribed", async () => {
    const listener: { send?: (payload: unknown) => void } = {}
    const off = vi.fn()
    mocks.subscribe.mockImplementation(
      async (event: string, cb: (payload: unknown) => void) => {
        expect(event).toBe(AGENT_EVENT_CHANNEL)
        listener.send = cb
        return off
      }
    )
    const seen: number[] = []
    const unsubscribe = subscribeAgentEvents((envelope) => {
      seen.push(envelope.seq)
    })
    await settle()
    const upsert = {
      seq: 1,
      connection_id: "conn-1",
      type: "item.upsert",
      item,
    }
    listener.send?.(upsert)
    listener.send?.({ connection_id: "conn-1", type: "thread.reset" })
    expect(seen).toEqual([1])

    unsubscribe()
    expect(off).toHaveBeenCalledTimes(1)
    listener.send?.({ seq: 2, connection_id: "conn-1", type: "thread.reset" })
    expect(seen).toEqual([1])
  })

  it("unsubscribes as soon as an early unsubscribe lands", async () => {
    const off = vi.fn()
    const landing: { land?: (unsubscribe: () => void) => void } = {}
    const pending = new Promise<() => void>((resolve) => {
      landing.land = resolve
    })
    mocks.subscribe.mockReturnValue(pending)
    const unsubscribe = subscribeAgentEvents(() => {})
    unsubscribe()
    landing.land?.(off)
    await settle()
    expect(off).toHaveBeenCalledTimes(1)
  })
})
