import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { ShellWebSocket } from "./shell-websocket"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"

let link: FakeShellLink

beforeEach(() => {
  vi.useFakeTimers()
  link = new FakeShellLink()
  enterRelayShell(link)
})

afterEach(() => {
  leaveRelayShell()
  vi.useRealTimers()
})

// Lets the socket's asynchronous steps (getting the port, its timers) run.
const settle = () => vi.advanceTimersByTimeAsync(0)

function thrownName(action: () => void): string | null {
  try {
    action()
  } catch (err) {
    return err instanceof DOMException ? err.name : String(err)
  }
  return null
}

function record(ws: ShellWebSocket) {
  const log: string[] = []
  const closes: CloseEvent[] = []
  const messages: unknown[] = []
  ws.onopen = () => log.push(`open:${ws.readyState}`)
  ws.onerror = () => log.push("error")
  ws.onmessage = (event) => {
    log.push("message")
    messages.push(event.data)
  }
  ws.onclose = (event) => {
    log.push("close")
    closes.push(event)
  }
  return { log, closes, messages }
}

async function openSocket(protocols?: string | string[]) {
  const ws = new ShellWebSocket(
    `${window.location.origin.replace(/^http/, "ws")}/ws/events`,
    protocols
  )
  const events = record(ws)
  await settle()
  const { id } = link.lastOpen()
  link.deliver({ type: "ws-accept", id, protocol: "codeg-events" })
  return { ws, id, ...events }
}

describe("ShellWebSocket", () => {
  it("has the standard state constants", () => {
    expect(ShellWebSocket.CONNECTING).toBe(0)
    expect(ShellWebSocket.OPEN).toBe(1)
    expect(ShellWebSocket.CLOSING).toBe(2)
    expect(ShellWebSocket.CLOSED).toBe(3)
    expect(ShellWebSocket.OPEN).toBe(WebSocket.OPEN)
  })

  it("asks the Shell to open the path and query, with the protocols", async () => {
    const ws = new ShellWebSocket(
      `${window.location.origin.replace(/^http/, "ws")}/ws/events?a=1&b=2`,
      ["codeg-events", "codeg-token.abc"]
    )
    expect(ws.readyState).toBe(ShellWebSocket.CONNECTING)
    expect(ws.protocol).toBe("")
    await settle()

    const open = link.lastOpen()
    expect(open).toMatchObject({
      type: "ws-open",
      path: "/ws/events",
      query: "a=1&b=2",
      protocols: ["codeg-events", "codeg-token.abc"],
    })
    expect(link.isListening(open.id)).toBe(true)
  })

  it("takes a relative address and a single protocol", async () => {
    const ws = new ShellWebSocket("/ws/browser-tunnel", "tunnel")
    await settle()
    expect(link.lastOpen()).toMatchObject({
      path: "/ws/browser-tunnel",
      query: "",
      protocols: ["tunnel"],
    })
    expect(ws.url).toBe(`${window.location.origin}/ws/browser-tunnel`)
  })

  it("refuses an address on another origin", () => {
    expect(
      thrownName(() => new ShellWebSocket("wss://elsewhere.example/ws/events"))
    ).toBe("SyntaxError")
    expect(
      thrownName(() => new ShellWebSocket("ftp://localhost/ws/events"))
    ).toBe("SyntaxError")
  })

  it("is OPEN before onopen runs, with the accepted protocol", async () => {
    const { ws, log } = await openSocket(["codeg-events"])
    expect(log).toEqual([`open:${ShellWebSocket.OPEN}`])
    expect(ws.readyState).toBe(ShellWebSocket.OPEN)
    expect(ws.protocol).toBe("codeg-events")
  })

  it("refuses to send while connecting", async () => {
    const ws = new ShellWebSocket("/ws/events")
    expect(thrownName(() => ws.send("x"))).toBe("InvalidStateError")
    await settle()
    expect(thrownName(() => ws.send("x"))).toBe("InvalidStateError")
    expect(link.posted("ws-send")).toHaveLength(0)
  })

  it("sends text and copies of binary data", async () => {
    const { ws, id } = await openSocket()
    const bytes = new Uint8Array([9, 1, 2, 3, 9])
    ws.send("hello")
    ws.send(bytes.subarray(1, 4))
    ws.send(bytes.buffer)

    const sends = link.posted("ws-send")
    expect(sends.map((m) => m.id)).toEqual([id, id, id])
    expect(sends[0].data).toBe("hello")
    expect(sends[1].data).toBeInstanceOf(ArrayBuffer)
    expect([...new Uint8Array(sends[1].data as ArrayBuffer)]).toEqual([1, 2, 3])
    expect(sends[2].data).not.toBe(bytes.buffer)
    expect([...new Uint8Array(sends[2].data as ArrayBuffer)]).toEqual([
      9, 1, 2, 3, 9,
    ])
  })

  it("delivers text and binary messages by binaryType", async () => {
    const { ws, id, messages } = await openSocket()
    const buffer = new Uint8Array([1, 2]).buffer

    link.deliver({ type: "ws-message", id, data: '{"channel":"x"}' })
    link.deliver({ type: "ws-message", id, data: buffer })
    ws.binaryType = "arraybuffer"
    link.deliver({ type: "ws-message", id, data: buffer })

    expect(messages[0]).toBe('{"channel":"x"}')
    expect(messages[1]).toBeInstanceOf(Blob)
    expect(messages[2]).toBe(buffer)
  })

  it("reports a refused upgrade as error, then close 1006", async () => {
    const ws = new ShellWebSocket("/ws/events")
    const { log, closes } = record(ws)
    await settle()
    const { id } = link.lastOpen()

    link.deliver({ type: "ws-reject", id, status: 401 })

    expect(log).toEqual(["error", "close"])
    expect(closes[0].code).toBe(1006)
    expect(closes[0].wasClean).toBe(false)
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
    expect(link.isListening(id)).toBe(false)
  })

  it("closes cleanly: CLOSING, ws-close to the Shell, then the Shell's close", async () => {
    const { ws, id, log, closes } = await openSocket()

    ws.close(4000, "bye")
    expect(ws.readyState).toBe(ShellWebSocket.CLOSING)
    expect(link.posted("ws-close")).toEqual([
      { type: "ws-close", id, code: 4000, reason: "bye" },
    ])
    // Closing twice says nothing more.
    ws.close()
    expect(link.posted("ws-close")).toHaveLength(1)
    // Sending while closing is dropped, not thrown.
    expect(thrownName(() => ws.send("late"))).toBeNull()
    expect(link.posted("ws-send")).toHaveLength(0)

    link.deliver({
      type: "ws-close",
      id,
      code: 4000,
      reason: "bye",
      wasClean: true,
    })
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
    expect(log).toEqual([`open:${ShellWebSocket.OPEN}`, "close"])
    expect(closes[0].code).toBe(4000)
    expect(closes[0].reason).toBe("bye")
    expect(closes[0].wasClean).toBe(true)
    expect(link.isListening(id)).toBe(false)
  })

  it("sends 1000 for a close without a code", async () => {
    const { ws, id } = await openSocket()
    ws.close()
    expect(link.posted("ws-close")).toEqual([
      { type: "ws-close", id, code: 1000, reason: "" },
    ])
  })

  it("gives up on a Shell that never confirms the close", async () => {
    const { ws, closes } = await openSocket()
    ws.close()
    await vi.advanceTimersByTimeAsync(5_000)
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
    expect(closes[0].code).toBe(1006)
    expect(closes[0].wasClean).toBe(false)
  })

  it("validates close arguments like a WebSocket", async () => {
    const { ws } = await openSocket()
    expect(thrownName(() => ws.close(1001))).toBe("InvalidAccessError")
    expect(thrownName(() => ws.close(5000))).toBe("InvalidAccessError")
    const longReason = "x".repeat(124)
    expect(thrownName(() => ws.close(1000, longReason))).toBe("SyntaxError")
    expect(ws.readyState).toBe(ShellWebSocket.OPEN)
  })

  it("reports ws-error, then the following close", async () => {
    const { ws, id, log, closes } = await openSocket()
    link.deliver({ type: "ws-error", id })
    link.deliver({
      type: "ws-close",
      id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
    expect(log).toEqual([`open:${ShellWebSocket.OPEN}`, "error", "close"])
    expect(closes[0].code).toBe(1006)
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
  })

  it("closes with 1006 when the tunnel is lost", async () => {
    const { ws, id, closes } = await openSocket()
    link.deliver({
      type: "ws-close",
      id,
      code: 1006,
      reason: "",
      wasClean: false,
    })
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
    expect(closes).toHaveLength(1)
    expect(closes[0].code).toBe(1006)
    expect(closes[0].wasClean).toBe(false)
    // Whatever arrives after that is not for this socket any more.
    link.deliver({ type: "ws-message", id, data: "late" })
    expect(closes).toHaveLength(1)
  })

  it("fails a socket closed while connecting, after the caller's code", async () => {
    const ws = new ShellWebSocket("/ws/events")
    const { log, closes } = record(ws)
    await settle()
    const { id } = link.lastOpen()

    ws.close()
    expect(ws.readyState).toBe(ShellWebSocket.CLOSING)
    expect(log).toEqual([])
    expect(link.posted("ws-close")).toEqual([
      { type: "ws-close", id, code: 1000, reason: "" },
    ])
    await settle()
    expect(log).toEqual(["error", "close"])
    expect(closes[0].code).toBe(1006)
    // A late accept does not reopen it.
    link.deliver({ type: "ws-accept", id, protocol: null })
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
  })

  it("opens nothing when closed before the port to the Shell exists", async () => {
    const ws = new ShellWebSocket("/ws/events")
    const { log } = record(ws)
    ws.close()
    await settle()
    expect(link.posted("ws-open")).toHaveLength(0)
    expect(log).toEqual(["error", "close"])
  })

  it("fails when there is no Shell to talk to", async () => {
    leaveRelayShell()
    const ws = new ShellWebSocket("/ws/events")
    const { log, closes } = record(ws)
    await settle()
    expect(log).toEqual(["error", "close"])
    expect(closes[0].code).toBe(1006)
    expect(ws.readyState).toBe(ShellWebSocket.CLOSED)
  })
})
