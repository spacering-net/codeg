import { beforeEach, expect, it, vi } from "vitest"

import { settleAgentSwitch } from "./conversation-source"

const { call } = vi.hoisted(() => ({ call: vi.fn() }))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
}))

const SOURCE = { conversation_id: 5, instance: "pi" }

beforeEach(() => call.mockReset())

it("settles a message, and gives it to the one who took it back", async () => {
  const message = { id: "op-1", text: "fix it" }
  call.mockResolvedValueOnce({ source: SOURCE, message })
  await expect(settleAgentSwitch(5, false)).resolves.toEqual({
    source: expect.objectContaining(SOURCE),
    message,
  })
  expect(call).toHaveBeenCalledWith("agent_switch_settle", {
    conversationId: 5,
    goesOn: false,
  })
  call.mockResolvedValueOnce({ source: SOURCE })
  const { message: none } = await settleAgentSwitch(5, false)
  expect(none ?? null).toBeNull()
})
