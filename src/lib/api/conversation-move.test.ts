import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({ call: vi.fn() }))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))

import {
  conversationStaysOnAccount,
  getConversationMoveFacts,
  setConversationStayOnAccount,
  switchConversationInstance,
} from "./conversation-move"

describe("conversation move api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
  })

  it("reads the facts and the plan", async () => {
    mocks.call.mockResolvedValue({
      facts: { target_ready: true },
      plan: { type: "transplant" },
    })
    await expect(getConversationMoveFacts(7, "codex@work")).resolves.toEqual({
      facts: { target_ready: true },
      plan: { type: "transplant" },
    })
    expect(mocks.call).toHaveBeenCalledWith("conversation_move_facts", {
      conversationId: 7,
      instance: "codex@work",
    })
  })

  it("reads a plan it doesn't know as unknown", async () => {
    mocks.call.mockResolvedValue({ facts: {}, plan: { type: "teleport" } })
    await expect(getConversationMoveFacts(7, "codex")).resolves.toEqual({
      facts: {},
      plan: { type: "unknown" },
    })
  })

  it("moves with the request as is", async () => {
    const outcome = { method: "resume_in_group", withdrawn_requests: 0 }
    mocks.call.mockResolvedValue(outcome)
    const req = {
      conversation_id: 7,
      instance_id: "codex@work",
      action: { type: "move" as const, stop_background_work: true },
    }
    await expect(switchConversationInstance(req)).resolves.toEqual(outcome)
    expect(mocks.call).toHaveBeenCalledWith("conversation_switch_instance", {
      req,
    })
  })

  it("reads and sets whether it stays on its account", async () => {
    mocks.call.mockResolvedValueOnce(true)
    await expect(conversationStaysOnAccount(7)).resolves.toBe(true)
    expect(mocks.call).toHaveBeenCalledWith("conversation_stays_on_account", {
      conversationId: 7,
    })
    mocks.call.mockResolvedValueOnce(null)
    await setConversationStayOnAccount(7, false)
    expect(mocks.call).toHaveBeenLastCalledWith(
      "conversation_set_stay_on_account",
      { conversationId: 7, stay: false }
    )
  })

  it("passes a move error on", async () => {
    mocks.call.mockRejectedValue({ type: "stale" })
    await expect(
      switchConversationInstance({
        conversation_id: 7,
        instance_id: "codex@work",
        action: { type: "move" },
      })
    ).rejects.toEqual({ type: "stale" })
  })
})
