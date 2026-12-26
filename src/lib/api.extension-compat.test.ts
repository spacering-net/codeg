/**
 * The compatibility adapters in `api.ts` (plan §11.4 "CP0 does not change
 * behavior"): the extension-aware backend answers outcomes, and
 * `acpPrompt`, `submitSessionFeedback`, `acpRespondPermission` and
 * `personalAgentRespondPermission` turn them back into exactly what their
 * callers handled before — the same value, or the same rejection.
 */

import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  acpPrompt,
  acpPromptOutcome,
  acpRespondPermission,
  acpRespondPermissionSettlement,
  exchangeSessionFeedbackHandle,
  personalAgentRespondPermission,
  submitSessionFeedback,
  submitSessionFeedbackOutcome,
} from "@/lib/api"
import { ConversationMovedError } from "@/lib/conversation-moved"
import {
  PermissionAnswerRefusedError,
  PromptDeniedError,
  promptSendArgs,
} from "@/lib/extensions/acp-compat"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import { isNoActiveTurnRejection, TurnBusyError } from "@/lib/turn-busy"
import type { FeedbackItem } from "@/lib/types"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
})

const item: FeedbackItem = {
  id: "6a0e",
  text: "use UserService",
  created_at: "2026-12-07T08:00:00Z",
  status: "delivered",
  delivered_at: "2026-12-07T08:00:01Z",
}
const display = { text: "use UserService", blocks: [] }

async function rejection(promise: Promise<unknown>): Promise<unknown> {
  try {
    await promise
  } catch (error) {
    return error
  }
  throw new Error("expected a rejection")
}

describe("acpPrompt", () => {
  const send = () =>
    acpPrompt("c-1", [{ type: "text", text: "hi" }], 3, 12, "optimistic-1")

  it("sends the same request as before", async () => {
    backend.answer("acp_prompt", { kind: "admitted", conversationId: 12 })
    await send()
    expect(backend.lastCall("acp_prompt")?.args).toEqual({
      connectionId: "c-1",
      blocks: [{ type: "text", text: "hi" }],
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-1",
    })
  })

  it("resolves when admitted, as it did on null", async () => {
    backend.answerOnce("acp_prompt", { kind: "admitted", conversationId: 12 })
    await expect(send()).resolves.toBeUndefined()
    backend.answerOnce("acp_prompt", null)
    await expect(send()).resolves.toBeUndefined()
  })

  it("rejects a denied prompt with the extension's reason", async () => {
    backend.answer("acp_prompt", {
      kind: "denied",
      reason: "secrets in the prompt",
      extension: "acme.guard",
    })
    const error = await rejection(send())
    expect(error).toBeInstanceOf(PromptDeniedError)
    expect((error as Error).message).toBe("secrets in the prompt")
  })

  it("rejects a rerouted prompt as a busy turn, so the draft is queued", async () => {
    backend.answer("acp_prompt", { kind: "rerouted", handle: "ph-1", display })
    expect(await rejection(send())).toBeInstanceOf(TurnBusyError)
  })

  it("keeps translating the backend's rejections as before", async () => {
    backend.failOnce(
      "acp_prompt",
      "turn already in progress for connection c-1"
    )
    expect(await rejection(send())).toBeInstanceOf(TurnBusyError)
    backend.failOnce("acp_prompt", {
      code: "turn_in_progress",
      message: "turn already in progress",
    })
    expect(await rejection(send())).toBeInstanceOf(TurnBusyError)
    backend.failOnce(
      "acp_prompt",
      "conversation moved to another folder (folder 9)"
    )
    expect(await rejection(send())).toBeInstanceOf(ConversationMovedError)
    const other = { code: "internal_error", message: "boom" }
    backend.failOnce("acp_prompt", other)
    expect(await rejection(send())).toBe(other)
  })

  it("hands the raw outcome and a queued handle to callers that want them", async () => {
    backend.answer("acp_prompt", { kind: "rerouted", handle: "ph-1", display })
    await expect(
      acpPromptOutcome("c-1", [], { promptHandle: "ph-0" })
    ).resolves.toEqual({ kind: "rerouted", handle: "ph-1", display })
    expect(backend.lastCall("acp_prompt")?.args).toMatchObject({
      promptHandle: "ph-0",
    })
  })

  it("asks to continue a cut-off turn, and hears that somebody else did", async () => {
    backend.answer("acp_prompt", { kind: "alreadyContinued" })
    const send = promptSendArgs([{ type: "text", text: "go on" }], {
      conversationId: 12,
      continuesCutOff: true,
    })
    await expect(
      acpPromptOutcome("c-1", send.blocks, send.options)
    ).resolves.toEqual({ kind: "alreadyContinued" })
    expect(backend.lastCall("acp_prompt")?.args).toMatchObject({
      conversationId: 12,
      continuesCutOff: true,
    })
  })
})

describe("submitSessionFeedback", () => {
  it("returns the submitted note unchanged", async () => {
    backend.answer("submit_session_feedback", { kind: "submitted", item })
    await expect(
      submitSessionFeedback("c-1", "use UserService")
    ).resolves.toEqual(item)
    expect(backend.lastCall("submit_session_feedback")?.args).toEqual({
      connectionId: "c-1",
      text: "use UserService",
      blocks: null,
    })
  })

  it("still accepts a bare note from an older backend", async () => {
    backend.answer("submit_session_feedback", item)
    await expect(submitSessionFeedback("c-1", "x")).resolves.toEqual(item)
  })

  it("rejects a rerouted note the way NoActiveTurn did", async () => {
    backend.answer("submit_session_feedback", {
      kind: "rerouted",
      handle: null,
      display,
    })
    const error = await rejection(submitSessionFeedback("c-1", "x"))
    expect(isNoActiveTurnRejection(error)).toBe(true)
  })

  it("rejects a denied note with the reason", async () => {
    backend.answer("submit_session_feedback", {
      kind: "denied",
      reason: "not during deploys",
    })
    const error = await rejection(submitSessionFeedback("c-1", "x"))
    expect(error).toBeInstanceOf(PromptDeniedError)
    expect(isNoActiveTurnRejection(error)).toBe(false)
  })

  it("passes other failures through unchanged", async () => {
    backend.fail("submit_session_feedback", "feedback is disabled")
    await expect(submitSessionFeedback("c-1", "x")).rejects.toBe(
      "feedback is disabled"
    )
  })

  it("hands the raw outcome to callers that want it", async () => {
    backend.answer("submit_session_feedback", {
      kind: "rerouted",
      handle: "ph-2",
      display,
    })
    await expect(submitSessionFeedbackOutcome("c-1", "x")).resolves.toEqual({
      kind: "rerouted",
      handle: "ph-2",
      display,
    })
  })

  it("trades a note for a prompt handle", async () => {
    backend.answer("exchange_session_feedback_handle", {
      handle: null,
      display,
    })
    await expect(exchangeSessionFeedbackHandle("c-1", "6a0e")).resolves.toEqual(
      {
        handle: null,
        display,
      }
    )
    expect(backend.lastCall("exchange_session_feedback_handle")?.args).toEqual({
      connectionId: "c-1",
      feedbackId: "6a0e",
    })
  })
})

describe("permission answers", () => {
  it("resolves with null, as before, when settled, when the request is gone, and on null", async () => {
    for (const answer of [{ kind: "settled" }, { kind: "notFound" }, null]) {
      backend.answerOnce("acp_respond_permission", answer)
      await expect(
        acpRespondPermission("c-1", "req-1", "allow-once")
      ).resolves.toBeNull()
    }
    expect(backend.lastCall("acp_respond_permission")?.args).toEqual({
      connectionId: "c-1",
      requestId: "req-1",
      optionId: "allow-once",
    })
  })

  it("rejects a refused answer with its reason, so the card stays", async () => {
    backend.answer("acp_respond_permission", {
      kind: "invalidState",
      reason: "the extension's switch is off",
    })
    const error = await rejection(
      acpRespondPermission("c-1", "req-1", "allow-once")
    )
    expect(error).toBeInstanceOf(PermissionAnswerRefusedError)
    expect((error as Error).message).toBe("the extension's switch is off")
  })

  it("passes a missing connection through unchanged", async () => {
    backend.fail("acp_respond_permission", "connection not found: c-1")
    await expect(
      acpRespondPermission("c-1", "req-1", "allow-once")
    ).rejects.toBe("connection not found: c-1")
  })

  it("reads the settlement for callers that want it", async () => {
    backend.answer("acp_respond_permission", { kind: "notFound" })
    await expect(
      acpRespondPermissionSettlement("c-1", "req-1", "x")
    ).resolves.toEqual({ kind: "notFound" })
  })

  it("adapts the assistant page's mirrored card the same way", async () => {
    backend.answerOnce("personal_agent_respond_permission", { kind: "settled" })
    await expect(
      personalAgentRespondPermission("req-1", "allow-once", 4)
    ).resolves.toBeNull()
    expect(backend.lastCall("personal_agent_respond_permission")?.args).toEqual(
      { requestId: "req-1", optionId: "allow-once", botId: 4 }
    )
    backend.answerOnce("personal_agent_respond_permission", {
      kind: "invalidState",
      reason: "decided by policy",
    })
    expect(
      await rejection(personalAgentRespondPermission("req-1", "allow-once"))
    ).toBeInstanceOf(PermissionAnswerRefusedError)
  })
})
