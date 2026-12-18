// @vitest-environment jsdom

import { afterEach, describe, expect, it } from "vitest"

import { SHELL_UPLOAD_MAX_FILE } from "../proto/wire.ts"
import { fakeChannel, flush, type FakePort } from "../testing/fake-port.ts"
import type {
  TunnelRequest,
  TunnelResponse,
  TunnelSocket,
  UploadRequest,
  UploadResult,
} from "../tunnel/client.ts"
import {
  AppBridge,
  HTTP_MAX_RESPONSE,
  SHELL_FEATURES,
  announceTunnelReady,
  type BridgeTunnel,
} from "./bridge.ts"

class FakeSocket implements TunnelSocket {
  protocol: string | null = null
  onaccept: TunnelSocket["onaccept"] = null
  onreject: TunnelSocket["onreject"] = null
  onmessage: TunnelSocket["onmessage"] = null
  onclose: TunnelSocket["onclose"] = null
  readonly path: string
  readonly query: string
  readonly protocols: string[]
  readonly sent: (string | ArrayBuffer)[] = []
  readonly closes: [number, string][] = []

  constructor(path: string, query: string, protocols: string[]) {
    this.path = path
    this.query = query
    this.protocols = protocols
  }

  send(data: string | ArrayBuffer): void {
    this.sent.push(data)
  }

  close(code: number, reason: string): void {
    this.closes.push([code, reason])
  }
}

interface UploadCall {
  request: UploadRequest
  resolve(result: UploadResult): void
  reject(error: unknown): void
}

interface FetchCall {
  request: TunnelRequest
  resolve(response: TunnelResponse): void
  reject(error: unknown): void
}

class FakeTunnel implements BridgeTunnel {
  readonly hostVersion = "0.55.0"
  readonly hostName = "Studio"
  readonly sockets: FakeSocket[] = []
  readonly uploads: UploadCall[] = []
  readonly fetches: FetchCall[] = []

  openWebSocket(path: string, query: string, protocols: string[]) {
    const socket = new FakeSocket(path, query, protocols)
    this.sockets.push(socket)
    return socket
  }

  upload(request: UploadRequest): Promise<UploadResult> {
    return new Promise((resolve, reject) => {
      this.uploads.push({ request, resolve, reject })
    })
  }

  fetch(request: TunnelRequest): Promise<TunnelResponse> {
    return new Promise((resolve, reject) => {
      this.fetches.push({ request, resolve, reject })
    })
  }
}

function streamOf(...chunks: Uint8Array[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk)
      controller.close()
    },
  })
}

async function readText(
  body: ReadableStream<Uint8Array> | null
): Promise<string> {
  if (!body) return ""
  return new Response(body).text()
}

interface Harness {
  bridge: AppBridge
  tunnel: FakeTunnel
  frame: Window
  /** What the bridge's callbacks currently return. */
  state: {
    tunnel: FakeTunnel | null
    frame: Window | null
    hostId: string | null
  }
  /** Languages the App said it is shown in. */
  locales: string[]
}

function harness(): Harness {
  const iframe = document.createElement("iframe")
  document.body.append(iframe)
  const frame = iframe.contentWindow
  if (!frame) throw new Error("jsdom gave the frame no window")
  const tunnel = new FakeTunnel()
  const state: Harness["state"] = { tunnel, frame, hostId: "host-a" }
  const locales: string[] = []
  const bridge = new AppBridge({
    origin: location.origin,
    frameWindow: () => state.frame,
    tunnel: () => state.tunnel,
    hostInfo: () => ({ hostVersion: "0.55.0", hostName: "Studio" }),
    hostId: () => state.hostId,
    onLocale: (locale) => locales.push(locale),
  })
  return { bridge, tunnel, frame, state, locales }
}

const HELLO = { type: "codeg-relay-hello", v: 1 }

interface Hello {
  handled: boolean
  /** The App's end of the port. */
  app: FakePort
  shell: FakePort
}

function hello(
  h: Harness,
  overrides: { source?: unknown; origin?: string; data?: unknown } = {}
): Hello {
  const { port1: app, port2: shell } = fakeChannel()
  const handled = h.bridge.handleWindowMessage({
    source: "source" in overrides ? overrides.source : h.frame,
    origin: overrides.origin ?? location.origin,
    data: "data" in overrides ? overrides.data : HELLO,
    ports: [shell],
  })
  return { handled, app, shell }
}

/** Opens socket `id` from the App and returns the tunnel's socket. */
async function openSocket(h: Harness, app: FakePort, id = "s1") {
  app.postMessage({
    type: "ws-open",
    id,
    path: "/ws/events",
    query: "token=a",
    protocols: [],
  })
  await flush()
  const socket = h.tunnel.sockets.at(-1)
  if (!socket) throw new Error("no socket opened")
  return socket
}

function closeMessage(id: string, code = 1006) {
  return { type: "ws-close", id, code, reason: "", wasClean: false }
}

afterEach(() => {
  document.body.replaceChildren()
})

describe("hello", () => {
  it("answers the App frame's hello with the Host's details", async () => {
    const h = harness()
    const { handled, app } = hello(h)
    expect(handled).toBe(true)
    await flush()
    expect(app.received).toEqual([
      {
        type: "hello-ack",
        v: 1,
        hostVersion: "0.55.0",
        hostName: "Studio",
        features: ["http", "tunnel-ready", "locale"],
      },
    ])
    expect(SHELL_FEATURES).toEqual(["http", "tunnel-ready", "locale"])
  })

  it("ignores hellos from anything but the frame on this origin", async () => {
    const h = harness()
    const attempts = [
      hello(h, { source: window }),
      hello(h, { source: null }),
      hello(h, { origin: "https://evil.example" }),
      hello(h, { data: { type: "codeg-relay-hello", v: 2 } }),
      hello(h, { data: { type: "something-else", v: 1 } }),
      hello(h, { data: "codeg-relay-hello" }),
    ]
    await flush()
    for (const attempt of attempts) {
      expect(attempt.handled).toBe(false)
      expect(attempt.app.received).toEqual([])
    }
  })

  it("hears the language the App is shown in", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({ type: "locale", locale: "zh-CN" })
    app.postMessage({ type: "locale", locale: 7 })
    await flush()
    expect(h.locales).toEqual(["zh-CN"])
  })

  it("ignores hellos while there is no frame", () => {
    const h = harness()
    h.state.frame = null
    expect(hello(h).handled).toBe(false)
  })

  it("ignores a hello without a port", () => {
    const h = harness()
    const handled = h.bridge.handleWindowMessage({
      source: h.frame,
      origin: location.origin,
      data: HELLO,
      ports: [],
    })
    expect(handled).toBe(false)
  })

  it("drops the previous document's port on a new hello", async () => {
    const h = harness()
    const first = hello(h)
    await flush()
    const socket = await openSocket(h, first.app)
    socket.onaccept?.(null)
    await flush()

    const second = hello(h)
    await flush()
    expect(socket.closes).toEqual([[1001, ""]])
    expect(first.shell.closed).toBe(true)
    expect(second.app.types()).toEqual(["hello-ack"])

    // The old socket's late events go nowhere.
    socket.onmessage?.("late")
    await flush()
    expect(first.app.types()).toEqual(["hello-ack", "ws-accept"])
  })
})

describe("WebSockets", () => {
  it("maps a socket's life onto the port", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({
      type: "ws-open",
      id: "s1",
      path: "/ws/events",
      query: "?a=1",
      protocols: ["codeg.v1"],
    })
    await flush()
    const socket = h.tunnel.sockets[0]
    expect(socket.path).toBe("/ws/events")
    // A leading `?` is tolerated and stripped.
    expect(socket.query).toBe("a=1")
    expect(socket.protocols).toEqual(["codeg.v1"])

    socket.onaccept?.("codeg.v1")
    socket.onmessage?.("text")
    const bytes = new ArrayBuffer(3)
    socket.onmessage?.(bytes)
    await flush()
    expect(app.received.slice(1)).toEqual([
      { type: "ws-accept", id: "s1", protocol: "codeg.v1" },
      { type: "ws-message", id: "s1", data: "text" },
      { type: "ws-message", id: "s1", data: bytes },
    ])

    app.postMessage({ type: "ws-send", id: "s1", data: "hi" })
    app.postMessage({ type: "ws-send", id: "s1", data: new ArrayBuffer(2) })
    app.postMessage({ type: "ws-send", id: "s1", data: 42 })
    await flush()
    expect(socket.sent).toHaveLength(2)
    expect(socket.sent[0]).toBe("hi")

    socket.onclose?.(1000, "bye", true)
    await flush()
    expect(app.received.at(-1)).toEqual({
      type: "ws-close",
      id: "s1",
      code: 1000,
      reason: "bye",
      wasClean: true,
    })
  })

  it("passes the App's close to the tunnel", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    socket.onaccept?.(null)
    app.postMessage({ type: "ws-close", id: "s1", code: 4000, reason: "x" })
    await flush()
    expect(socket.closes).toEqual([[4000, "x"]])
  })

  it("does not send before the socket is accepted", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    app.postMessage({ type: "ws-send", id: "s1", data: "early" })
    await flush()
    expect(socket.sent).toEqual([])
  })

  it("reports a refused socket", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    socket.onreject?.(403)
    await flush()
    expect(app.received.at(-1)).toEqual({
      type: "ws-reject",
      id: "s1",
      status: 403,
    })
  })

  it("fails a socket that closes before it was accepted", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    socket.onclose?.(1011, "", false)
    await flush()
    expect(app.received.slice(1)).toEqual([
      { type: "ws-error", id: "s1" },
      closeMessage("s1"),
    ])
  })

  it("reports an unclean close as an error first", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    socket.onaccept?.(null)
    socket.onclose?.(1006, "", false)
    await flush()
    expect(app.types().slice(-2)).toEqual(["ws-error", "ws-close"])
  })

  it("drops a socket the App gave up on before it was accepted", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    app.postMessage({ type: "ws-close", id: "s1", code: 1000, reason: "" })
    await flush()
    expect(socket.closes).toEqual([[1000, ""]])
    // The App settled it already: nothing more about it reaches the App.
    socket.onaccept?.(null)
    socket.onclose?.(1006, "", false)
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })

  it("fails sockets that cannot be opened", async () => {
    const h = harness()
    const { app } = hello(h)
    h.state.tunnel = null
    app.postMessage({ type: "ws-open", id: "a", path: "/ws", query: "" })
    app.postMessage({ type: "ws-open", id: "b", path: 7, query: "" })
    await flush()
    expect(app.received.slice(1)).toEqual([
      { type: "ws-error", id: "a" },
      closeMessage("a"),
      { type: "ws-error", id: "b" },
      closeMessage("b"),
    ])
  })

  it("closes every socket when the tunnel is lost", async () => {
    const h = harness()
    const { app } = hello(h)
    const open = await openSocket(h, app, "open")
    open.onaccept?.(null)
    await openSocket(h, app, "pending")
    await flush()
    h.bridge.tunnelLost()
    await flush()
    expect(app.received.slice(2)).toEqual([
      closeMessage("open"),
      { type: "ws-error", id: "pending" },
      closeMessage("pending"),
    ])
    // Late events of the dead tunnel's sockets are ignored.
    open.onclose?.(1006, "", false)
    await flush()
    expect(app.received).toHaveLength(5)
  })
})

describe("uploads", () => {
  function file(text: string, name = "a.txt") {
    return new File([text], name, { type: "text/plain" })
  }

  it("uploads through the tunnel and reports progress", async () => {
    const h = harness()
    const { app } = hello(h)
    const files = [{ field: "file", file: file("abc") }]
    app.postMessage({
      type: "upload",
      id: "u1",
      path: "/api/upload?folder=1",
      fields: [["name", "a.txt"]],
      files,
    })
    await flush()
    const call = h.tunnel.uploads[0]
    expect(call.request.path).toBe("/api/upload?folder=1")
    expect(call.request.fields).toEqual([["name", "a.txt"]])
    expect(call.request.files).toEqual(files)

    call.request.onProgress(1, 3)
    call.resolve({ status: 200, headers: [["x-a", "1"]], body: "{}" })
    await flush()
    expect(app.received.slice(1)).toEqual([
      { type: "upload-progress", id: "u1", sent: 1, total: 3 },
      {
        type: "upload-done",
        id: "u1",
        status: 200,
        headers: [["x-a", "1"]],
        body: "{}",
      },
    ])
  })

  it("refuses a file over the limit before sending anything", async () => {
    const h = harness()
    const { app } = hello(h)
    const big = {
      name: "big.bin",
      size: SHELL_UPLOAD_MAX_FILE + 1,
      slice: () => new Blob(),
    }
    app.postMessage({
      type: "upload",
      id: "u1",
      path: "/api/upload",
      fields: [],
      files: [{ field: "file", file: big }],
    })
    await flush()
    expect(h.tunnel.uploads).toHaveLength(0)
    expect(app.received.at(-1)).toMatchObject({
      type: "upload-error",
      id: "u1",
      code: "too_large",
    })
  })

  it("passes the tunnel's failure code on", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({
      type: "upload",
      id: "u1",
      path: "/api/upload",
      fields: [],
      files: [{ field: "file", file: file("x") }],
    })
    await flush()
    h.tunnel.uploads[0].reject({ code: "too_large", message: "no" })
    await flush()
    expect(app.received.at(-1)).toMatchObject({
      type: "upload-error",
      id: "u1",
      code: "too_large",
    })
  })

  it("aborts a cancelled upload without reporting it", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({
      type: "upload",
      id: "u1",
      path: "/api/upload",
      fields: [],
      files: [{ field: "file", file: file("x") }],
    })
    await flush()
    const call = h.tunnel.uploads[0]
    app.postMessage({ type: "upload-cancel", id: "u1" })
    await flush()
    expect(call.request.signal.aborted).toBe(true)
    call.reject({ code: "aborted" })
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })

  it("fails uploads in flight when the tunnel is lost", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({
      type: "upload",
      id: "u1",
      path: "/api/upload",
      fields: [],
      files: [{ field: "file", file: file("x") }],
    })
    await flush()
    h.bridge.tunnelLost()
    await flush()
    expect(h.tunnel.uploads[0].request.signal.aborted).toBe(true)
    expect(app.received.at(-1)).toMatchObject({
      type: "upload-error",
      id: "u1",
      code: "tunnel",
    })
  })

  it("rejects a malformed upload", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage({ type: "upload", id: "u1", path: "/x", fields: "no" })
    await flush()
    expect(h.tunnel.uploads).toHaveLength(0)
    expect(app.received.at(-1)).toMatchObject({
      type: "upload-error",
      code: "tunnel",
    })
  })
})

describe("http over the port", () => {
  function request(overrides: Record<string, unknown> = {}) {
    return {
      type: "http",
      id: "h1",
      method: "POST",
      path: "/api/long_call",
      query: "",
      headers: [
        ["content-type", "application/json"],
        ["x-codeg-timeout-ms", "1800000"],
      ],
      body: new TextEncoder().encode('{"a":1}').slice().buffer,
      ...overrides,
    }
  }

  it("sends the request through the tunnel and answers with all of it", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    const call = h.tunnel.fetches[0]
    expect(call.request.method).toBe("POST")
    expect(call.request.path).toBe("/api/long_call")
    expect(call.request.headers).toEqual([
      ["content-type", "application/json"],
      ["x-codeg-timeout-ms", "1800000"],
      ["content-length", "7"],
    ])
    expect(await readText(call.request.body)).toBe('{"a":1}')
    expect(call.request.signal?.aborted).toBe(false)

    const enc = new TextEncoder()
    call.resolve({
      status: 200,
      headers: [["content-type", "application/json"]],
      body: streamOf(enc.encode('{"ok":'), enc.encode("true}")),
    })
    await flush()
    await flush()
    const done = app.received.at(-1) as {
      type: string
      id: string
      status: number
      headers: [string, string][]
      body: ArrayBuffer
    }
    expect(done).toMatchObject({
      type: "http-done",
      id: "h1",
      status: 200,
      headers: [["content-type", "application/json"]],
    })
    expect(new TextDecoder().decode(done.body)).toBe('{"ok":true}')
  })

  it("answers a response without a body with a null body", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request({ body: null }))
    await flush()
    const call = h.tunnel.fetches[0]
    expect(call.request.body).toBeNull()
    call.resolve({ status: 204, headers: [], body: null })
    await flush()
    expect(app.received.at(-1)).toEqual({
      type: "http-done",
      id: "h1",
      status: 204,
      headers: [],
      body: null,
    })
  })

  it("aborts a cancelled request without reporting it", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    const call = h.tunnel.fetches[0]
    app.postMessage({ type: "http-cancel", id: "h1" })
    await flush()
    expect(call.request.signal?.aborted).toBe(true)
    call.reject({ code: "reset" })
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })

  it("fails requests in flight when the tunnel is lost", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    h.bridge.tunnelLost()
    await flush()
    expect(h.tunnel.fetches[0].request.signal?.aborted).toBe(true)
    expect(app.received.at(-1)).toMatchObject({
      type: "http-error",
      id: "h1",
      code: "tunnel",
    })
  })

  it("aborts requests in flight when the App document goes away", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    h.bridge.reset()
    expect(h.tunnel.fetches[0].request.signal?.aborted).toBe(true)
  })

  it("reports the tunnel's failure", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    h.tunnel.fetches[0].reject(new Error("tunnel gone"))
    await flush()
    expect(app.received.at(-1)).toMatchObject({
      type: "http-error",
      id: "h1",
      code: "tunnel",
    })
  })

  it("refuses a response larger than the limit", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request())
    await flush()
    h.tunnel.fetches[0].resolve({
      status: 200,
      headers: [],
      body: streamOf(new Uint8Array(HTTP_MAX_RESPONSE + 1)),
    })
    await flush()
    await flush()
    expect(app.received.at(-1)).toMatchObject({
      type: "http-error",
      id: "h1",
      code: "tunnel",
    })
  })

  it("rejects malformed requests and has no tunnel to use", async () => {
    const h = harness()
    const { app } = hello(h)
    app.postMessage(request({ id: "a", path: "api/x" }))
    app.postMessage(request({ id: "b", method: "GET /" }))
    app.postMessage(request({ id: "c", headers: "x" }))
    app.postMessage(request({ id: "d", body: "text" }))
    await flush()
    h.state.tunnel = null
    app.postMessage(request({ id: "e" }))
    await flush()
    expect(h.tunnel.fetches).toHaveLength(0)
    expect(
      app.received
        .slice(1)
        .map((m) => [(m as { id: string }).id, (m as { code: string }).code])
    ).toEqual([
      ["a", "tunnel"],
      ["b", "tunnel"],
      ["c", "tunnel"],
      ["d", "tunnel"],
      ["e", "tunnel"],
    ])
  })
})

describe("requests outliving their App document", () => {
  function longCall(id = "h1") {
    return {
      type: "http",
      id,
      method: "POST",
      path: "/api/long_call",
      query: "",
      headers: [],
      body: null,
    }
  }

  it("drops the port when the frame loads another document", async () => {
    const h = harness()
    const element = new EventTarget()
    const frame = { document: {}, frameElement: element }
    h.state.frame = frame as unknown as Window
    const { app } = hello(h, { source: frame })
    app.postMessage(longCall())
    await flush()
    const signal = h.tunnel.fetches[0].request.signal

    // The same document finishing its load changes nothing.
    element.dispatchEvent(new Event("load"))
    expect(signal?.aborted).toBe(false)

    frame.document = {}
    element.dispatchEvent(new Event("load"))
    expect(signal?.aborted).toBe(true)
    announceTunnelReady()
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })

  it("drops the port when it reports itself closed", async () => {
    const h = harness()
    const { port1: app, port2: shell } = fakeChannel()
    const onClose: (() => void)[] = []
    Object.assign(shell, {
      addEventListener: (type: string, listener: () => void) => {
        if (type === "close") onClose.push(listener)
      },
    })
    h.bridge.handleWindowMessage({
      source: h.frame,
      origin: location.origin,
      data: HELLO,
      ports: [shell],
    })
    app.postMessage(longCall())
    await flush()
    expect(onClose).toHaveLength(1)
    onClose[0]()
    expect(h.tunnel.fetches[0].request.signal?.aborted).toBe(true)
  })

  it("cancels requests in flight when the Shell page goes away", async () => {
    const h = harness()
    const { app } = hello(h)
    const socket = await openSocket(h, app)
    app.postMessage(longCall())
    await flush()
    h.bridge.abortRequests()
    await flush()
    expect(h.tunnel.fetches[0].request.signal?.aborted).toBe(true)
    expect(app.received.at(-1)).toMatchObject({
      type: "http-error",
      id: "h1",
      code: "tunnel",
    })
    // Sockets end with the tunnel, not here.
    expect(socket.closes).toEqual([])
  })
})

describe("tunnel ready", () => {
  it("tells the App that has said hello", async () => {
    const h = harness()
    const { app } = hello(h)
    announceTunnelReady()
    await flush()
    expect(app.received.at(-1)).toEqual({ type: "tunnel-ready" })
  })

  it("is a no-op without an App port", async () => {
    const h = harness()
    expect(() => announceTunnelReady()).not.toThrow()
    const { app } = hello(h)
    h.bridge.reset()
    announceTunnelReady()
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })
})

describe("open conversation", () => {
  const open = (conversationId: number) => ({
    type: "open-conversation",
    conversationId,
  })

  it("forwards at once to an App that has said hello", async () => {
    const h = harness()
    const { app } = hello(h)
    h.bridge.requestOpenConversation("host-a", 7)
    await flush()
    expect(app.received).toEqual([
      expect.objectContaining({ type: "hello-ack" }),
      open(7),
    ])
  })

  it("waits for the App's hello, then forwards after the ack", async () => {
    const h = harness()
    h.bridge.requestOpenConversation("host-a", 7)
    const { app } = hello(h)
    await flush()
    expect(app.types()).toEqual(["hello-ack", "open-conversation"])
    expect(app.received[1]).toEqual(open(7))
  })

  it("keeps only the latest request while waiting", async () => {
    const h = harness()
    h.bridge.requestOpenConversation("host-a", 7)
    h.bridge.requestOpenConversation("host-a", 8)
    const { app } = hello(h)
    await flush()
    expect(app.received.slice(1)).toEqual([open(8)])
  })

  it("forwards a request once, to one App document", async () => {
    const h = harness()
    h.bridge.requestOpenConversation("host-a", 7)
    const first = hello(h)
    await flush()
    const second = hello(h)
    await flush()
    expect(first.app.types()).toEqual(["hello-ack", "open-conversation"])
    expect(second.app.types()).toEqual(["hello-ack"])
  })

  it("keeps a waiting request across a replaced frame", async () => {
    const h = harness()
    h.bridge.requestOpenConversation("host-a", 7)
    h.bridge.reset()
    const { app } = hello(h)
    await flush()
    expect(app.received.slice(1)).toEqual([open(7)])
  })

  it("drops a request for another computer when it is due", async () => {
    const h = harness()
    h.bridge.requestOpenConversation("host-b", 7)
    const { app } = hello(h)
    await flush()
    expect(app.types()).toEqual(["hello-ack"])

    // Dropped, not kept for later.
    h.state.hostId = "host-b"
    const again = hello(h)
    await flush()
    expect(again.app.types()).toEqual(["hello-ack"])
  })

  it("checks the computer connected at forwarding time", async () => {
    const h = harness()
    h.state.hostId = "host-b"
    h.bridge.requestOpenConversation("host-a", 7)
    h.state.hostId = "host-a"
    const { app } = hello(h)
    await flush()
    expect(app.received.slice(1)).toEqual([open(7)])
  })

  it("keeps a request made while reconnecting until the tunnel is ready", async () => {
    const h = harness()
    const { app } = hello(h)
    h.state.hostId = null
    h.bridge.requestOpenConversation("host-a", 7)
    await flush()
    expect(app.types()).toEqual(["hello-ack"])

    h.state.hostId = "host-a"
    h.bridge.tunnelReady()
    await flush()
    expect(app.received.slice(1)).toEqual([open(7)])

    // Forwarded once.
    h.bridge.tunnelReady()
    await flush()
    expect(app.types()).toEqual(["hello-ack", "open-conversation"])
  })

  it("drops a request made while reconnecting if another computer connects", async () => {
    const h = harness()
    const { app } = hello(h)
    h.state.hostId = null
    h.bridge.requestOpenConversation("host-a", 7)

    h.state.hostId = "host-b"
    h.bridge.tunnelReady()
    h.state.hostId = "host-a"
    h.bridge.tunnelReady()
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })

  it("ignores malformed requests", async () => {
    const h = harness()
    const { app } = hello(h)
    h.bridge.requestOpenConversation("", 7)
    h.bridge.requestOpenConversation("host-a", 0)
    h.bridge.requestOpenConversation("host-a", 1.5)
    h.bridge.requestOpenConversation("host-a", Number.NaN)
    await flush()
    expect(app.types()).toEqual(["hello-ack"])
  })
})
