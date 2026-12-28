/** Messages and notes whose answer can get lost: sent under an id, asked again
 *  by it. */

import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  acpPromptsSent,
  acpSendPrompt,
  submitSessionFeedbackOutcome,
} from "@/lib/api"
import { ConnectionReplacedError } from "@/lib/connection-replaced"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import { TurnBusyError } from "@/lib/turn-busy"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
})

describe("acpSendPrompt", () => {
  const send = () =>
    acpSendPrompt(null, [{ type: "text", text: "hi" }], {
      conversationId: 12,
      clientMessageId: "optimistic-1",
    })

  it("sends the message under its id", async () => {
    backend.answer("acp_send_prompt", { kind: "admitted", conversationId: 12 })
    await expect(send()).resolves.toEqual({
      kind: "admitted",
      conversationId: 12,
    })
    expect(backend.lastCall("acp_send_prompt")?.args).toEqual({
      connectionId: null,
      blocks: [{ type: "text", text: "hi" }],
      folderId: null,
      conversationId: 12,
      clientMessageId: "optimistic-1",
    })
  })

  it.each([[{ sending: true }], [{ unknown: true }]])(
    "says %o as the server does",
    async (answer) => {
      backend.answer("acp_send_prompt", answer)
      await expect(send()).resolves.toEqual(answer)
    }
  )

  it("rejects like a message sent without asking", async () => {
    backend.failOnce("acp_send_prompt", {
      code: "turn_in_progress",
      message: "turn already in progress for this connection",
    })
    await expect(send()).rejects.toBeInstanceOf(TurnBusyError)
    backend.failOnce("acp_send_prompt", {
      code: "invalid_input",
      message:
        "the conversation goes on at another connection (conversation 12)",
    })
    await expect(send()).rejects.toBeInstanceOf(ConnectionReplacedError)
  })
})

it("asks what is known of messages without sending any", async () => {
  const known = { "m-1": "sent", "m-2": "notSent" }
  backend.answer("acp_prompts_sent", known)
  await expect(acpPromptsSent(["m-1", "m-2"])).resolves.toEqual(known)
  expect(backend.calls.map((call) => [call.command, call.args])).toEqual([
    ["acp_prompts_sent", { ids: ["m-1", "m-2"] }],
  ])
})

it("names a note that may be submitted again", async () => {
  backend.answer("submit_session_feedback", {
    kind: "rerouted",
    handle: null,
    display: { text: "use UserService", blocks: [] },
  })
  await submitSessionFeedbackOutcome("c-1", "use UserService", null, "note-1")
  expect(backend.lastCall("submit_session_feedback")?.args).toEqual({
    connectionId: "c-1",
    text: "use UserService",
    blocks: null,
    requestId: "note-1",
  })
})
