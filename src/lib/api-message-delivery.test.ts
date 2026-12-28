/** Messages and notes whose answer can get lost: sent under an id, asked again
 *  by it. */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import {
  acpPromptOutcome,
  acpPromptsSent,
  acpSendPrompt,
  submitSessionFeedbackOutcome,
  type PromptSendWatch,
} from "@/lib/api"
import { ConnectionReplacedError } from "@/lib/connection-replaced"
import {
  createMockTransport,
  unsupportedCommandError,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import { DeliveryUnknownError, isAnswerLost } from "@/lib/prompt-delivery"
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

describe("a message sent until it is answered", () => {
  const ADMITTED = { kind: "admitted", conversationId: 12 }
  const send = (watch?: PromptSendWatch, clientMessageId = "optimistic-1") =>
    acpPromptOutcome("c-1", [{ type: "text", text: "hi" }], {
      conversationId: 12,
      clientMessageId,
      watch,
    })

  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it("asks again under the same id while the server is still sending it", async () => {
    backend.answerOnce("acp_send_prompt", { sending: true })
    backend.answerOnce("acp_send_prompt", { sending: true })
    backend.answer("acp_send_prompt", ADMITTED)

    await expect(send()).resolves.toEqual(ADMITTED)

    expect(backend.commands()).toEqual(
      Array.from({ length: 3 }, () => "acp_send_prompt")
    )
    const [first, ...others] = backend.calls
    expect(first.args.clientMessageId).toBe("optimistic-1")
    expect(first.options).toMatchObject({ untilAnswered: true })
    // One half hour for all of them, not one for each.
    for (const other of others) {
      expect(other.args).toEqual(first.args)
      expect(other.options).toEqual(first.options)
    }
  })

  it("gives up after half an hour, without saying that it wasn't sent", async () => {
    backend.answer("acp_send_prompt", () => {
      vi.setSystemTime(Date.now() + 10 * 60_000)
      return { sending: true }
    })

    const failure = await send().catch((error: unknown) => error)

    expect(isAnswerLost(failure)).toBe(true)
    expect(backend.calls).toHaveLength(3)
  })

  it("says that nobody knows, whichever way the backend puts it", async () => {
    backend.answer("acp_send_prompt", { unknown: true })
    await expect(send()).rejects.toBeInstanceOf(DeliveryUnknownError)

    backend = createMockTransport({ mode: "tauri" })
    backend.fail(
      "acp_prompt",
      "it isn't known whether this message reached the agent"
    )
    await expect(send()).rejects.toBeInstanceOf(DeliveryUnknownError)
  })

  it("tells when the server falls silent, and when it speaks again", async () => {
    const onSilence = vi.fn()
    const answer = backend.defer("acp_send_prompt")
    const sent = send({ onSilence })

    await vi.advanceTimersByTimeAsync(10_000)
    expect(onSilence).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(5_000)
    expect(onSilence.mock.calls).toEqual([[true]])

    answer.resolve(ADMITTED)
    await sent
    expect(onSilence.mock.calls).toEqual([[true], [false]])
    await vi.advanceTimersByTimeAsync(60_000)
    expect(onSilence).toHaveBeenCalledTimes(2)
  })

  it("goes on waiting quietly for one that was stopped, and sends nothing", async () => {
    const onSilence = vi.fn()
    const stop = new AbortController()
    const answer = backend.defer("acp_send_prompt")
    const sent = send({ onSilence, signal: stop.signal })
    await vi.advanceTimersByTimeAsync(10_000)
    stop.abort()
    // An ask that is out may not be cut short: this server is an older one.
    const older = unsupportedCommandError("acp_send_prompt", "web")
    answer.reject(older)
    await expect(sent).rejects.toBe(older)

    // What became of it is being asked meanwhile.
    await vi.advanceTimersByTimeAsync(5_000)
    expect(onSilence.mock.calls).toEqual([[true]])
    expect(backend.commands()).toEqual(["acp_send_prompt"])
  })

  it.each(["web", "remote"] as const)(
    "sends it once, as ever, over an older server (%s)",
    async (mode) => {
      backend = createMockTransport({ mode })
      backend.fail(
        "acp_send_prompt",
        unsupportedCommandError("acp_send_prompt", mode)
      )
      const lost = new TypeError("Failed to fetch")
      backend.fail("acp_prompt", lost)
      const sentBefore: string[][] = []
      const onNoRecord = () => sentBefore.push(backend.commands())

      await expect(send({ onNoRecord })).rejects.toBe(lost)
      await vi.advanceTimersByTimeAsync(3_600_000)

      expect(backend.commands()).toEqual(["acp_send_prompt", "acp_prompt"])
      expect(backend.lastCall("acp_prompt")?.options).toBeUndefined()
      // Said before the message went.
      expect(sentBefore).toEqual([["acp_send_prompt"]])
    }
  )

  it("sends it once to the page's own backend, and one without an id anywhere", async () => {
    backend.answer("acp_prompt", ADMITTED)
    await send(undefined, "")
    expect(backend.commands()).toEqual(["acp_prompt"])

    backend = createMockTransport({ mode: "tauri" })
    backend.answer("acp_prompt", ADMITTED)
    await send()
    expect(backend.commands()).toEqual(["acp_prompt"])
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

describe("a note whose answer got lost", () => {
  const LOST = new TypeError("Failed to fetch")
  const OVER = {
    kind: "rerouted",
    handle: null,
    display: { text: "use UserService", blocks: [] },
  }
  const submit = () =>
    submitSessionFeedbackOutcome("c-1", "use UserService", null, "note-1")

  it("is asked about under its id", async () => {
    backend.failOnce("submit_session_feedback", LOST)
    backend.answer("submit_session_feedback", OVER)
    backend.answer("acp_prompts_sent", {})

    await expect(submit()).resolves.toEqual(OVER)

    const [first, again] = backend.callsTo("submit_session_feedback")
    expect(again.args).toEqual(first.args)
    expect(again.options).toMatchObject({ untilAnswered: true })
  })

  it("goes in once where the server would take it for another one", async () => {
    backend.fail("submit_session_feedback", LOST)
    backend.fail(
      "acp_prompts_sent",
      unsupportedCommandError("acp_prompts_sent", "web")
    )

    await expect(submit()).rejects.toBe(LOST)
    expect(backend.callsTo("submit_session_feedback")).toHaveLength(1)
  })

  it("stays unanswered when Codeg was started anew meanwhile", async () => {
    backend.failOnce("submit_session_feedback", LOST)
    backend.fail("submit_session_feedback", {
      code: "task_execution_failed",
      message: "connection not found: c-1",
    })
    backend.answer("acp_prompts_sent", {})

    await expect(submit()).rejects.toBe(LOST)
  })

  it("is not repeated after an answer, whatever it said", async () => {
    const refused = { code: "invalid_input", message: "too long" }
    backend.fail("submit_session_feedback", refused)

    await expect(submit()).rejects.toEqual(refused)
    expect(backend.commands()).toEqual(["submit_session_feedback"])
  })
})
