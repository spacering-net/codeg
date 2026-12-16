// @vitest-environment node

import { describe, expect, it } from "vitest"

import { fakeChannel, flush, type FakePort } from "../testing/fake-port.ts"
import type { SwFetchMessage } from "../sw/protocol.ts"
import type { TunnelRequest, TunnelResponse } from "../tunnel/client.ts"
import { FetchServer, type FetchTunnel } from "./fetch-server.ts"

function buffer(text: string): ArrayBuffer {
  const bytes = new TextEncoder().encode(text)
  const copy = new ArrayBuffer(bytes.byteLength)
  new Uint8Array(copy).set(bytes)
  return copy
}

function decode(data: unknown): string {
  return new TextDecoder().decode(data as ArrayBuffer)
}

interface Call {
  request: TunnelRequest
  resolve(response: TunnelResponse): void
  reject(error: unknown): void
}

class FakeTunnel implements FetchTunnel {
  readonly calls: Call[] = []

  fetch(request: TunnelRequest): Promise<TunnelResponse> {
    return new Promise((resolve, reject) => {
      this.calls.push({ request, resolve, reject })
    })
  }
}

function fetchMessage(overrides: Partial<SwFetchMessage> = {}) {
  const message: SwFetchMessage = {
    type: "fetch",
    v: 1,
    gen: 2,
    method: "GET",
    path: "/api/x",
    query: "q=1",
    headers: [["accept", "*/*"]],
    body: "none",
    bytes: null,
    ...overrides,
  }
  return message
}

interface Harness {
  server: FetchServer
  tunnel: FakeTunnel
  /** The worker's end of the exchange. */
  sw: FakePort
  page: FakePort
}

function harness(gen: number | null = 2, withTunnel = true): Harness {
  const tunnel = new FakeTunnel()
  const server = new FetchServer({
    tunnel: () => (withTunnel ? tunnel : null),
    gen: () => gen,
  })
  const { port1: sw, port2: page } = fakeChannel()
  return { server, tunnel, sw, page }
}

function textStream(
  chunks: string[],
  onCancel: () => void = () => {}
): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder()
  return new ReadableStream<Uint8Array>({
    pull(controller) {
      const next = chunks.shift()
      if (next === undefined) controller.close()
      else controller.enqueue(encoder.encode(next))
    },
    cancel() {
      onCancel()
    },
  })
}

describe("FetchServer", () => {
  it("refuses requests of another generation", async () => {
    const h = harness(3)
    h.server.handle(fetchMessage(), h.page)
    await flush()
    expect(h.sw.received).toEqual([{ type: "fail", reason: "switched" }])
    expect(h.tunnel.calls).toHaveLength(0)
  })

  it("refuses requests while there is no tunnel", async () => {
    const h = harness(2, false)
    h.server.handle(fetchMessage(), h.page)
    await flush()
    expect(h.sw.received).toEqual([{ type: "fail", reason: "tunnel" }])
  })

  it("sends the request through the tunnel as it came", () => {
    const h = harness()
    h.server.handle(fetchMessage(), h.page)
    expect(h.tunnel.calls).toHaveLength(1)
    expect(h.tunnel.calls[0].request).toEqual({
      method: "GET",
      path: "/api/x",
      query: "q=1",
      headers: [["accept", "*/*"]],
      body: null,
      signal: expect.any(AbortSignal),
    })
    expect(h.tunnel.calls[0].request.signal?.aborted).toBe(false)
    expect(h.server.pending).toBe(1)
  })

  it("withdraws a request the worker cancels before its head", () => {
    const h = harness()
    h.server.handle(fetchMessage(), h.page)
    const signal = h.tunnel.calls[0].request.signal
    h.server.abortAll()
    expect(signal?.aborted).toBe(true)
  })

  it("answers a response without a body with its head only", async () => {
    const h = harness()
    h.server.handle(fetchMessage(), h.page)
    h.tunnel.calls[0].resolve({ status: 204, headers: [], body: null })
    await flush()
    expect(h.sw.received).toEqual([
      { type: "head", status: 204, headers: [], body: false },
    ])
    expect(h.server.pending).toBe(0)
  })

  it("hands out the body one piece per pull", async () => {
    const h = harness()
    h.server.handle(fetchMessage(), h.page)
    h.tunnel.calls[0].resolve({
      status: 200,
      headers: [["content-type", "text/plain"]],
      body: textStream(["a", "b"]),
    })
    await flush()
    expect(h.sw.received).toEqual([
      {
        type: "head",
        status: 200,
        headers: [["content-type", "text/plain"]],
        body: true,
      },
    ])
    h.sw.postMessage({ type: "pull" })
    await flush()
    h.sw.postMessage({ type: "pull" })
    await flush()
    expect(h.sw.types()).toEqual(["head", "chunk", "chunk"])
    expect(decode((h.sw.received[1] as { data: unknown }).data)).toBe("a")
    expect(decode((h.sw.received[2] as { data: unknown }).data)).toBe("b")
    h.sw.postMessage({ type: "pull" })
    await flush()
    expect(h.sw.types()).toEqual(["head", "chunk", "chunk", "end"])
    expect(h.server.pending).toBe(0)
  })

  it("stops reading when the worker cancels", async () => {
    const h = harness()
    const cancelled: boolean[] = []
    h.server.handle(fetchMessage(), h.page)
    h.tunnel.calls[0].resolve({
      status: 200,
      headers: [],
      body: textStream(["a"], () => cancelled.push(true)),
    })
    await flush()
    h.sw.postMessage({ type: "cancel" })
    await flush()
    expect(cancelled).toEqual([true])
    expect(h.server.pending).toBe(0)
  })

  it("reports a failed request as a tunnel failure", async () => {
    const h = harness()
    h.server.handle(fetchMessage(), h.page)
    h.tunnel.calls[0].reject(new Error("reset"))
    await flush()
    expect(h.sw.received).toEqual([{ type: "fail", reason: "tunnel" }])
    expect(h.server.pending).toBe(0)
  })

  it("passes a buffered request body", async () => {
    const h = harness()
    const message = fetchMessage({
      method: "POST",
      body: "buffer",
      bytes: buffer("payload"),
    })
    h.server.handle(message, h.page)
    const body = h.tunnel.calls[0].request.body
    expect(await new Response(body).text()).toBe("payload")
  })

  it("pulls a streamed request body from the worker", async () => {
    const h = harness()
    h.server.handle(fetchMessage({ method: "POST", body: "stream" }), h.page)
    const body = h.tunnel.calls[0].request.body
    const text = new Response(body).text()
    await flush()
    expect(h.sw.types()).toEqual(["body-pull"])
    h.sw.postMessage({ type: "body-chunk", data: buffer("up") })
    await flush()
    h.sw.postMessage({ type: "body-chunk", data: buffer("load") })
    await flush()
    h.sw.postMessage({ type: "body-end" })
    expect(await text).toBe("upload")
  })

  it("fails the request body when the worker does", async () => {
    const h = harness()
    h.server.handle(fetchMessage({ method: "PUT", body: "stream" }), h.page)
    const body = h.tunnel.calls[0].request.body
    const text = new Response(body).text()
    await flush()
    h.sw.postMessage({ type: "body-error" })
    await expect(text).rejects.toThrow()
  })

  it("ends every exchange when the tunnel goes away", async () => {
    const h = harness()
    const second = fakeChannel()
    h.server.handle(fetchMessage(), h.page)
    h.server.handle(fetchMessage(), second.port2)
    h.tunnel.calls[1].resolve({
      status: 200,
      headers: [],
      body: textStream(["a"]),
    })
    await flush()
    expect(h.server.pending).toBe(2)
    h.server.abortAll()
    await flush()
    expect(h.sw.received).toEqual([{ type: "fail", reason: "tunnel" }])
    expect(second.port1.types()).toEqual(["head", "error"])
    expect(h.server.pending).toBe(0)
  })
})
