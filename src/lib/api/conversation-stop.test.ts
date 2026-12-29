import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  answerStop,
  getConversationStop,
  listConversationStops,
} from "./conversation-stop"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

const STOP = {
  conversation_id: 5,
  attempt_id: "a1",
  instance: "codex",
  reason: "usage_limit",
  phase: "asking",
}

beforeEach(() => call.mockReset())

describe("conversation stop calls", () => {
  it("reads one, or that there is none", async () => {
    call.mockResolvedValueOnce(STOP)
    await expect(getConversationStop(5)).resolves.toEqual(STOP)
    call.mockResolvedValueOnce(null)
    await expect(getConversationStop(6)).resolves.toBeNull()
    expect(call.mock.calls).toEqual([
      ["conversation_stop_get", { conversationId: 5 }],
      ["conversation_stop_get", { conversationId: 6 }],
    ])
  })

  it("reads a reason it doesn't know as another one", async () => {
    call.mockResolvedValueOnce({ ...STOP, reason: "a_later_one" })
    await expect(getConversationStop(5)).resolves.toMatchObject({
      reason: "other",
    })
  })

  it("lists them, without what it can't read", async () => {
    call.mockResolvedValueOnce([STOP, null])
    await expect(listConversationStops()).resolves.toEqual([STOP])
    expect(call).toHaveBeenCalledWith("conversation_stops_list")
  })

  it("answers one alone unless told otherwise", async () => {
    call.mockResolvedValue([{ conversation_id: 5, done: true }])
    await answerStop({
      conversationId: 5,
      attemptId: "a1",
      action: { type: "wait" },
    })
    const others = [{ conversation_id: 6, attempt_id: "b1" }]
    await answerStop({
      conversationId: 5,
      attemptId: "a1",
      action: { type: "switch", to: "codex@work" },
      remember: true,
      others,
    })
    expect(call.mock.calls).toEqual([
      [
        "source_stop_answer",
        {
          conversationId: 5,
          attemptId: "a1",
          action: { type: "wait" },
          remember: false,
          others: [],
        },
        { timeoutMs: 600_000 },
      ],
      [
        "source_stop_answer",
        {
          conversationId: 5,
          attemptId: "a1",
          action: { type: "switch", to: "codex@work" },
          remember: true,
          others,
        },
        { timeoutMs: 600_000 },
      ],
    ])
  })
})
