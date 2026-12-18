// @vitest-environment node

import { describe, expect, it } from "vitest"

import { fakeChannel, flush, type FakePort } from "../testing/fake-port.ts"
import {
  HEAD_TIMEOUT_MAX_MS,
  HEAD_TIMEOUT_MS,
  forwardRequest,
  headTimeoutFor,
  type ForwardDeps,
  type ForwardInput,
} from "./forward.ts"
import { RELAY_HEADER, type SwFetchMessage } from "./protocol.ts"

function buffer(text: string): ArrayBuffer {
  const bytes = new TextEncoder().encode(text)
  const copy = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(copy).set(bytes)
  return copy
}

function input(overrides: Partial<ForwardInput> = {}): ForwardInput {
  return {
    gen: 3,
    method: "GET",
    path: "/api/thing",
    query: "a=1",
    headers: [["accept", "application/json"]],
    body: { kind: "none" },
    ...overrides,
  }
}

interface Harness {
  deps: ForwardDeps
  /** The page's end of the exchange. */
  page: FakePort
  posted: SwFetchMessage[]
  lifetimes: Promise<unknown>[]
}

function harness(overrides: Partial<ForwardDeps> = {}): Harness {
  const { port1, port2 } = fakeChannel()
  const posted: SwFetchMessage[] = []
  const lifetimes: Promise<unknown>[] = []
  const deps: ForwardDeps = {
    post: (message) => {
      posted.push(message)
    },
    channel: () => ({
      port1,
      port2: port2 as unknown as Transferable,
    }),
    waitUntil: (promise) => {
      lifetimes.push(promise)
    },
    shellAlive: async () => true,
    headTimeoutMs: 5_000,
    watchdogMs: 60_000,
    ...overrides,
  }
  return { deps, page: port2, posted, lifetimes }
}

/** Answers every "pull" with the next chunk, then "end". */
function serveBody(page: FakePort, chunks: string[]): void {
  page.onmessage = (event) => {
    const m = event.data as { type?: string }
    if (m.type !== "pull") return
    const next = chunks.shift()
    if (next === undefined) page.postMessage({ type: "end" })
    else page.postMessage({ type: "chunk", data: buffer(next) })
  }
}

describe("forwardRequest", () => {
  it("hands the request to the Shell with its generation", async () => {
    const h = harness()
    const pending = forwardRequest(input(), h.deps)
    expect(h.posted).toHaveLength(1)
    expect(h.posted[0]).toMatchObject({
      type: "fetch",
      v: 1,
      gen: 3,
      method: "GET",
      path: "/api/thing",
      query: "a=1",
      headers: [["accept", "application/json"]],
      body: "none",
      bytes: null,
    })
    h.page.postMessage({ type: "head", status: 204, headers: [], body: false })
    expect((await pending).status).toBe(204)
  })

  it("passes a buffered body along with the request", async () => {
    const h = harness()
    const bytes = buffer("payload")
    const pending = forwardRequest(
      input({ method: "POST", body: { kind: "buffer", bytes } }),
      h.deps
    )
    expect(h.posted[0].body).toBe("buffer")
    expect(h.posted[0].bytes).toBe(bytes)
    h.page.postMessage({ type: "head", status: 201, headers: [], body: false })
    expect((await pending).status).toBe(201)
  })

  it("streams the response body as the browser reads it", async () => {
    const h = harness()
    serveBody(h.page, ["hello ", "world"])
    const pending = forwardRequest(input(), h.deps)
    h.page.postMessage({
      type: "head",
      status: 200,
      headers: [["content-type", "text/plain"]],
      body: true,
    })
    const response = await pending
    expect(response.status).toBe(200)
    expect(response.headers.get("content-type")).toBe("text/plain")
    expect(await response.text()).toBe("hello world")
    // The worker stays alive exactly as long as the exchange.
    await expect(Promise.all(h.lifetimes)).resolves.toBeDefined()
  })

  it.each([204, 205, 304])("gives status %i no body", async (status) => {
    const h = harness()
    const pending = forwardRequest(input(), h.deps)
    h.page.postMessage({ type: "head", status, headers: [], body: true })
    const response = await pending
    expect(response.status).toBe(status)
    expect(response.body).toBeNull()
    await flush()
    expect(h.page.types()).toContain("cancel")
  })

  it("gives HEAD no body", async () => {
    const h = harness()
    const pending = forwardRequest(input({ method: "HEAD" }), h.deps)
    h.page.postMessage({ type: "head", status: 200, headers: [], body: true })
    const response = await pending
    expect(response.status).toBe(200)
    expect(response.body).toBeNull()
  })

  it("answers 502 for a status a Response cannot carry", async () => {
    for (const status of [99, 100, 199, 600, 200.5]) {
      const h = harness()
      const pending = forwardRequest(input(), h.deps)
      h.page.postMessage({ type: "head", status, headers: [], body: true })
      const response = await pending
      expect(response.status).toBe(502)
      expect(response.headers.get(RELAY_HEADER)).toBe("bad-response")
      await flush()
      expect(h.page.types()).toContain("cancel")
    }
  })

  it("answers 504 when no head arrives in time", async () => {
    const h = harness({ headTimeoutMs: 10 })
    const response = await forwardRequest(input(), h.deps)
    expect(response.status).toBe(504)
    expect(response.headers.get(RELAY_HEADER)).toBe("timeout")
    await flush()
    expect(h.page.types()).toContain("cancel")
  })

  it("maps the page's refusals", async () => {
    const switched = harness()
    const a = forwardRequest(input(), switched.deps)
    switched.page.postMessage({ type: "fail", reason: "switched" })
    const refused = await a
    expect(refused.status).toBe(503)
    expect(refused.headers.get(RELAY_HEADER)).toBe("switched")

    const lost = harness()
    const b = forwardRequest(input(), lost.deps)
    lost.page.postMessage({ type: "fail", reason: "tunnel" })
    expect((await b).status).toBe(502)
  })

  it("answers 502 when the Shell window is gone", async () => {
    const h = harness({ shellAlive: async () => false, watchdogMs: 10 })
    const response = await forwardRequest(input(), h.deps)
    expect(response.status).toBe(502)
    expect(response.headers.get(RELAY_HEADER)).toBe("shell-gone")
  })

  it("feeds a streamed request body on demand and caps it", async () => {
    const h = harness({ maxBody: 8 })
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(6))
        controller.enqueue(new Uint8Array(4))
        controller.close()
      },
    })
    const pending = forwardRequest(
      input({ method: "POST", body: { kind: "stream", stream } }),
      h.deps
    )
    expect(h.posted[0].body).toBe("stream")
    h.page.postMessage({ type: "body-pull" })
    await flush()
    expect(h.page.types()).toEqual(["body-chunk"])
    h.page.postMessage({ type: "body-pull" })
    const response = await pending
    expect(response.status).toBe(413)
    expect(response.headers.get(RELAY_HEADER)).toBe("too-large")
    await flush()
    expect(h.page.types()).toContain("body-error")
  })

  it("ends a request body that fits", async () => {
    const h = harness()
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array([1, 2, 3]))
        controller.close()
      },
    })
    const pending = forwardRequest(
      input({ method: "PUT", body: { kind: "stream", stream } }),
      h.deps
    )
    h.page.postMessage({ type: "body-pull" })
    await flush()
    h.page.postMessage({ type: "body-pull" })
    await flush()
    expect(h.page.types()).toEqual(["body-chunk", "body-end"])
    h.page.postMessage({ type: "head", status: 200, headers: [], body: false })
    expect((await pending).status).toBe(200)
  })

  it("tells the page when the browser drops the response", async () => {
    const h = harness()
    const pending = forwardRequest(input(), h.deps)
    h.page.postMessage({ type: "head", status: 200, headers: [], body: true })
    const response = await pending
    await response.body?.cancel()
    await flush()
    expect(h.page.types()).toContain("cancel")
    await expect(Promise.all(h.lifetimes)).resolves.toBeDefined()
  })

  it("errors the body when the tunnel fails mid-response", async () => {
    const h = harness()
    const pending = forwardRequest(input(), h.deps)
    h.page.postMessage({ type: "head", status: 200, headers: [], body: true })
    const response = await pending
    h.page.postMessage({ type: "error" })
    await expect(response.text()).rejects.toThrow()
  })

  it("drops the exchange when the App aborts before the head", async () => {
    const abort = new AbortController()
    const h = harness({ signal: abort.signal })
    const pending = forwardRequest(input(), h.deps)
    abort.abort()
    const response = await pending
    expect(response.status).toBe(502)
    expect(response.headers.get(RELAY_HEADER)).toBe("aborted")
    await flush()
    expect(h.page.types()).toContain("cancel")
    await expect(Promise.all(h.lifetimes)).resolves.toBeDefined()
  })

  it("cuts the body off when the App aborts mid-response", async () => {
    const abort = new AbortController()
    const h = harness({ signal: abort.signal })
    const pending = forwardRequest(input(), h.deps)
    h.page.postMessage({ type: "head", status: 200, headers: [], body: true })
    const response = await pending
    abort.abort()
    await flush()
    expect(h.page.types()).toContain("cancel")
    await expect(response.text()).rejects.toThrow()
  })

  it("does not post a request the App already aborted", async () => {
    const abort = new AbortController()
    abort.abort()
    const h = harness({ signal: abort.signal })
    const response = await forwardRequest(input(), h.deps)
    expect(response.status).toBe(502)
    expect(h.posted).toHaveLength(0)
  })
})

describe("headTimeoutFor", () => {
  it("keeps the default without a usable header", () => {
    expect(headTimeoutFor(null)).toBe(HEAD_TIMEOUT_MS)
    expect(headTimeoutFor("")).toBe(HEAD_TIMEOUT_MS)
    expect(headTimeoutFor("soon")).toBe(HEAD_TIMEOUT_MS)
    expect(headTimeoutFor("-5")).toBe(HEAD_TIMEOUT_MS)
    expect(headTimeoutFor("1e9")).toBe(HEAD_TIMEOUT_MS)
  })

  it("waits the App's timeout plus a margin, within bounds", () => {
    expect(headTimeoutFor("120000")).toBe(130_000)
    expect(headTimeoutFor(" 600000 ")).toBe(610_000)
    // Never shorter than the default, never longer than the cap.
    expect(headTimeoutFor("1000")).toBe(HEAD_TIMEOUT_MS)
    expect(headTimeoutFor("999999999999")).toBe(HEAD_TIMEOUT_MAX_MS)
  })
})
