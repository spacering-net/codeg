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
})
