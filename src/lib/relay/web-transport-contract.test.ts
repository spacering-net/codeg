// WebTransport's whole use of a WebSocket, run against the Shell's stand-in:
// whatever the transport needs from a socket, `ShellWebSocket` must give in
// the same way, or the app inside a relay Shell loses its live events.

import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"

import {
  WebTransport,
  defaultWebSocketFactory,
  type TransportWebSocket,
} from "@/lib/transport/web-transport"
import type { AttachHandlers } from "@/lib/transport/types"

import { ShellWebSocket } from "./shell-websocket"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"

let link: FakeShellLink
let fetchMock: Mock
let nativeWebSocket: Mock

const settle = () => vi.advanceTimersByTimeAsync(0)

const ready = JSON.stringify({ channel: "__ready__", payload: null })

function handlers(): AttachHandlers {
  return {
    onSnapshot: vi.fn(),
    onReplay: vi.fn(),
    onEvent: vi.fn(),
    onDetached: vi.fn(),
  }
}

function sentFrames(id: string): Record<string, unknown>[] {
  return link
    .posted("ws-send")
    .filter((message) => message.id === id)
    .map((message) => JSON.parse(message.data as string))
}

beforeEach(() => {
  vi.useFakeTimers()
  link = new FakeShellLink()
  enterRelayShell(link)
  // A token left in this origin's storage must not travel: the Host's bridge
  // authenticates the tunnel.
  localStorage.setItem("codeg_token", "stale-token")
  fetchMock = vi.fn()
  vi.stubGlobal("fetch", fetchMock)
  nativeWebSocket = vi.fn(() => {
    throw new Error("the browser's WebSocket must not be used in the Shell")
  })
  vi.stubGlobal("WebSocket", nativeWebSocket)
})

afterEach(() => {
  leaveRelayShell()
  vi.unstubAllGlobals()
  vi.useRealTimers()
  localStorage.clear()
})

describe("WebTransport over ShellWebSocket", () => {
  it("picks the Shell's socket by default inside the Shell", () => {
    const socket: TransportWebSocket = defaultWebSocketFactory("/ws/events", [
      "codeg-events",
    ])
    expect(socket).toBeInstanceOf(ShellWebSocket)
    expect(nativeWebSocket).not.toHaveBeenCalled()
  })

  it("connects, attaches, delivers events, reconnects and closes", async () => {
    const t = new WebTransport(window.location.origin)
    const onReady = vi.fn()
    const onReconnect = vi.fn()
    t.onReady(onReady)
    t.onReconnect(onReconnect)

    // The event stream opens the socket on first use; an attach made before
    // the socket is open waits for it.
    const stream = t.eventStream()
    const sub = stream.attach("conn-1", {}, handlers())
    await settle()

    const first = link.lastOpen()
    expect(first).toMatchObject({
      path: "/ws/events",
      query: "",
      protocols: ["codeg-events"],
    })
    expect(nativeWebSocket).not.toHaveBeenCalled()

    // Open: the pending attach goes out over the Shell.
    link.deliver({ type: "ws-accept", id: first.id, protocol: "codeg-events" })
    expect(sentFrames(first.id)).toEqual([
      {
        action: "attach",
        subscription_id: sub.subscriptionId,
        connection_id: "conn-1",
        reads_transcript: true,
      },
    ])

    // Ready: connected, and subscribers see the channel's payloads.
    link.deliver({ type: "ws-message", id: first.id, data: ready })
    expect(t.getConnectionSnapshot()).toBe("connected")
    expect(onReady).toHaveBeenCalledTimes(1)
    expect(onReconnect).not.toHaveBeenCalled()

    const onEvent = vi.fn()
    await t.subscribe("acp://event", onEvent)
    link.deliver({
      type: "ws-message",
      id: first.id,
      data: JSON.stringify({ channel: "acp://event", payload: { n: 1 } }),
    })
    expect(onEvent).toHaveBeenCalledWith({ n: 1 })

    // The tunnel drops: the Shell closes the socket with 1006.
    link.deliver({
      type: "ws-close",
      id: first.id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    expect(fetchMock).not.toHaveBeenCalled()

    // The usual backoff probes the Host through the Shell's service worker,
    // without a token, then opens a new socket.
    fetchMock.mockResolvedValue({
      status: 200,
      ok: true,
      headers: new Headers(),
    })
    await vi.advanceTimersByTimeAsync(1_000)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe(`${window.location.origin}/api/health`)
    expect(init.headers).not.toHaveProperty("Authorization")

    const second = link.lastOpen()
    expect(second.id).not.toBe(first.id)
    expect(second.protocols).toEqual(["codeg-events"])
    link.deliver({ type: "ws-accept", id: second.id, protocol: null })
    expect(sentFrames(second.id)).toHaveLength(1)
    link.deliver({ type: "ws-message", id: second.id, data: ready })
    expect(t.getConnectionSnapshot()).toBe("connected")
    expect(onReconnect).toHaveBeenCalledTimes(1)

    // Going away closes the socket through the Shell.
    t.destroy()
    expect(link.posted("ws-close")).toEqual([
      { type: "ws-close", id: second.id, code: 1000, reason: "" },
    ])
  })

  it("treats a ws-error like a failing socket and recovers", async () => {
    const t = new WebTransport(window.location.origin)
    t.eventStream()
    await settle()
    const { id } = link.lastOpen()
    link.deliver({ type: "ws-accept", id, protocol: null })
    link.deliver({ type: "ws-message", id, data: ready })

    link.deliver({ type: "ws-error", id })
    // The transport's `onerror` closes the socket itself.
    expect(link.posted("ws-close")).toEqual([
      { type: "ws-close", id, code: 1000, reason: "" },
    ])
    link.deliver({
      type: "ws-close",
      id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    t.destroy()
  })

  it("reconnects when the Shell refuses the socket", async () => {
    const t = new WebTransport(window.location.origin)
    t.eventStream()
    await settle()
    const { id } = link.lastOpen()

    link.deliver({ type: "ws-reject", id, status: 502 })

    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    t.destroy()
  })

  it("reconnects at once when the Shell says its tunnel is back", async () => {
    const t = new WebTransport(window.location.origin)
    t.eventStream()
    await settle()
    const first = link.lastOpen()
    link.deliver({ type: "ws-accept", id: first.id, protocol: null })
    link.deliver({ type: "ws-message", id: first.id, data: ready })
    expect(link.tunnelReadyListenerCount()).toBe(1)

    // Connected: nothing to do.
    link.deliverTunnelReady()
    await settle()
    expect(fetchMock).not.toHaveBeenCalled()

    link.deliver({
      type: "ws-close",
      id: first.id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
    expect(t.getConnectionSnapshot()).toBe("reconnecting")
    fetchMock.mockResolvedValue({
      status: 200,
      ok: true,
      headers: new Headers(),
    })
    // Before any backoff has run out.
    link.deliverTunnelReady()
    await settle()
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(link.lastOpen().id).not.toBe(first.id)
    // Listening once, whatever the number of sockets.
    expect(link.tunnelReadyListenerCount()).toBe(1)

    t.destroy()
    expect(link.tunnelReadyListenerCount()).toBe(0)
  })
})

describe("WebTransport.call inside the Shell", () => {
  const LONG = 30 * 60_000

  function ok(body: string) {
    return { status: 200, ok: true, text: async () => body }
  }

  it("states its timeout on every call", async () => {
    const t = new WebTransport(window.location.origin)
    fetchMock.mockResolvedValue(ok("{}"))
    await t.call("short_call")
    const [, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(init.headers).toMatchObject({ "x-codeg-timeout-ms": "60000" })
    t.destroy()
  })

  it("sends a long call over the port when the Shell can carry it", async () => {
    link.features.add("http")
    const t = new WebTransport(window.location.origin)
    const pending = t.call<{ ok: boolean }>(
      "long_call",
      { a: 1 },
      { timeoutMs: LONG }
    )
    await settle()
    expect(fetchMock).not.toHaveBeenCalled()
    const [sent] = link.posted("http")
    expect(sent).toMatchObject({
      method: "POST",
      path: "/api/long_call",
      query: "",
    })
    expect(sent.headers).toContainEqual(["x-codeg-timeout-ms", String(LONG)])
    expect(new TextDecoder().decode(sent.body as ArrayBuffer)).toBe('{"a":1}')

    const reply = new TextEncoder().encode('{"ok":true}')
    const body = new ArrayBuffer(reply.byteLength)
    new Uint8Array(body).set(reply)
    link.deliver({
      type: "http-done",
      id: sent.id,
      status: 200,
      headers: [],
      body,
    })
    await expect(pending).resolves.toEqual({ ok: true })
    t.destroy()
  })

  it("cancels a long call in the Shell when it times out", async () => {
    link.features.add("http")
    const t = new WebTransport(window.location.origin)
    const outcome = t
      .call("long_call", {}, { timeoutMs: LONG })
      .catch((error: unknown) => error)
    await settle()
    const [sent] = link.posted("http")
    await vi.advanceTimersByTimeAsync(LONG)
    expect(await outcome).toMatchObject({ message: "Request timed out" })
    expect(link.posted("http-cancel")).toEqual([
      { type: "http-cancel", id: sent.id },
    ])
    t.destroy()
  })

  it("uses the worker for a long call when the Shell cannot carry it", async () => {
    const t = new WebTransport(window.location.origin)
    fetchMock.mockResolvedValue(ok("{}"))
    await t.call("long_call", {}, { timeoutMs: LONG })
    expect(fetchMock).toHaveBeenCalledTimes(1)
    expect(link.posted("http")).toHaveLength(0)
    t.destroy()
  })
})
