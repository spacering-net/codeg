import { beforeEach, expect, it, vi } from "vitest"

import { settleAgentSwitch, switchSource } from "./conversation-source"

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
  expect(call).toHaveBeenCalledWith(
    "agent_switch_settle",
    { conversationId: 5, goesOn: false },
    { timeoutMs: 600_000 }
  )
  call.mockResolvedValueOnce({ source: SOURCE })
  const { message: none } = await settleAgentSwitch(5, false)
  expect(none ?? null).toBeNull()
})

it("waits for an agent that is slow to start when it switches", async () => {
  call.mockResolvedValueOnce(SOURCE)
  await expect(
    switchSource({ conversationId: 5, to: "codex@work", when: "now" })
  ).resolves.toMatchObject(SOURCE)
  expect(call).toHaveBeenCalledWith(
    "source_switch",
    expect.objectContaining({
      conversationId: 5,
      to: "codex@work",
      keepAll: false,
    }),
    { timeoutMs: 600_000 }
  )
})
