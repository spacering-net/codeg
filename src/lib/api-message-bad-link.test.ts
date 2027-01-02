/** A message sent from a browser or a phone over a link that loses answers:
 *  the page's own code down to `fetch`. */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const web = vi.hoisted(() => ({ transport: null as WebTransport | null }))

vi.mock("@/lib/transport", async () => ({
  ...(await import("@/lib/extensions/mock-transport")).mockTransportModule(),
  getTransport: () => web.transport,
  isDesktop: () => false,
  getActiveRemoteConnectionId: () => null,
}))

import { acpPromptOutcome, submitSessionFeedbackOutcome } from "@/lib/api"
import { isConnectionGoneError } from "@/lib/connection-teardown"
import { isAnswerLost } from "@/lib/prompt-delivery"
import { WebTransport } from "@/lib/transport/web-transport"

const MINUTE = 60_000
const ADMITTED = { kind: "admitted", conversationId: 12 }

const answer = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status })
/** What a relay says when it doesn't reach the computer. */
const gateway = (status: number) => new Response("<html>", { status })

const fetchMock = vi.fn<(url: string, init: RequestInit) => unknown>()
const asked = () =>
  fetchMock.mock.calls.map(([url, init]) => ({
    command: url.slice(url.lastIndexOf("/") + 1),
    id: JSON.parse(String(init.body)).clientMessageId as string,
  }))

/** A request that goes nowhere: only its sender ends it. */
const hang = (_url: string, init: RequestInit) =>
  new Promise((_, reject) => {
    init.signal?.addEventListener("abort", () =>
      reject(new DOMException("Aborted", "AbortError"))
    )
  })

const send = (signal?: AbortSignal) =>
  acpPromptOutcome("c-1", [{ type: "text", text: "hi" }], {
    conversationId: 12,
    clientMessageId: "optimistic-1",
    watch: { signal },
  })

/** The link is good again, and time enough goes by for whatever still
 *  repeats. */
async function reach(reply: unknown): Promise<void> {
  fetchMock.mockImplementation(async () => answer(reply))
  window.dispatchEvent(new Event("online"))
  await vi.advanceTimersByTimeAsync(31 * MINUTE)
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.stubGlobal("fetch", fetchMock)
  fetchMock.mockReset()
  localStorage.setItem("codeg_token", "tok")
  web.transport = new WebTransport("http://localhost")
})

afterEach(() => {
  web.transport?.destroy()
  vi.unstubAllGlobals()
  vi.useRealTimers()
  localStorage.clear()
})

describe("a message over a link that loses answers", () => {
  it("is asked about under its id until the server is reached again", async () => {
    fetchMock
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValueOnce(gateway(502))
      .mockResolvedValueOnce(gateway(504))
      .mockResolvedValueOnce(answer({ sending: true }))
      .mockResolvedValueOnce(answer(ADMITTED))

    const sent = send()
    await vi.advanceTimersByTimeAsync(MINUTE)

    await expect(sent).resolves.toEqual(ADMITTED)
    expect(asked()).toEqual(
      Array.from({ length: 5 }, () => ({
        command: "acp_send_prompt",
        id: "optimistic-1",
      }))
    )
  })

  it("isn't sent any more half an hour later", async () => {
    fetchMock.mockImplementation(async () => gateway(502))
    const sent = send().catch((error: unknown) => error)

    await vi.advanceTimersByTimeAsync(31 * MINUTE)
    const asks = fetchMock.mock.calls.length
    expect(isAnswerLost(await sent)).toBe(true)

    await reach(ADMITTED)
    expect(fetchMock).toHaveBeenCalledTimes(asks)
  })

  it.each<[string, typeof hang]>([
    ["nothing gets through", async () => gateway(502)],
    ["a request is out", hang],
  ])("isn't sent any more once it is stopped while %s", async (_, reply) => {
    fetchMock.mockImplementation(reply)
    const stop = new AbortController()
    const sent = send(stop.signal).catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(5_000)
    const asks = fetchMock.mock.calls.length
    expect(asks).toBeGreaterThan(0)

    stop.abort()
    // Its answer is lost: what became of it is still to be asked.
    expect(isAnswerLost(await sent)).toBe(true)
    await reach(ADMITTED)
    expect(fetchMock).toHaveBeenCalledTimes(asks)
  })

  it("certainly wasn't sent when Codeg was started anew and says so", async () => {
    fetchMock
      .mockRejectedValueOnce(new TypeError("Failed to fetch"))
      .mockResolvedValueOnce(
        answer(
          {
            code: "task_execution_failed",
            message: "connection not found: c-1",
          },
          500
        )
      )

    const failure = send().catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(MINUTE)

    expect(isConnectionGoneError(await failure)).toBe(true)
    expect(fetchMock).toHaveBeenCalledTimes(2)
  })

  it("goes out once over a server that can't be asked", async () => {
    fetchMock
      .mockResolvedValueOnce(
        answer({ code: "not_implemented", message: "HTTP 501" }, 501)
      )
      .mockRejectedValue(new TypeError("Failed to fetch"))

    const failure = send().catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(31 * MINUTE)

    expect(await failure).toBeInstanceOf(TypeError)
    expect(asked().map(({ command }) => command)).toEqual([
      "acp_send_prompt",
      "acp_prompt",
    ])
  })
})

describe("a note over a link that loses answers", () => {
  const LOST = new TypeError("Failed to fetch")
  const ITEM = { id: "n-1", text: "go left", created_at: "", status: "pending" }
  const submit = (turn: AbortSignal) =>
    submitSessionFeedbackOutcome("c-1", "go left", null, "note-1", turn)
  const submits = () =>
    asked().filter(({ command }) => command === "submit_session_feedback")

  it.each<[string, number]>([
    ["the server isn't reached again", 1],
    ["it is asked about", 2],
  ])(
    "doesn't go into another turn that begins while %s",
    async (_while, atLeast) => {
      fetchMock.mockRejectedValueOnce(LOST)
      if (atLeast > 1) fetchMock.mockResolvedValueOnce(answer({}))
      fetchMock.mockRejectedValue(LOST)
      const turn = new AbortController()
      const submitted = submit(turn.signal).catch((error: unknown) => error)
      await vi.advanceTimersByTimeAsync(5_000)
      const before = submits().length
      expect(before).toBeGreaterThanOrEqual(atLeast)

      turn.abort()
      expect(await submitted).toBe(LOST)
      await reach({ kind: "submitted", item: ITEM })
      expect(submits()).toHaveLength(before)
    }
  )

  it("goes in once the link is good again while its turn runs", async () => {
    const submitted = { kind: "submitted", item: ITEM }
    fetchMock
      .mockRejectedValueOnce(LOST)
      .mockResolvedValueOnce(answer({}))
      .mockResolvedValueOnce(answer(submitted))
    const sent = submit(new AbortController().signal)
    await vi.advanceTimersByTimeAsync(MINUTE)
    await expect(sent).resolves.toEqual(submitted)
    expect(submits()).toHaveLength(2)
  })
})
