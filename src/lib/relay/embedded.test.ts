import { afterEach, describe, expect, it, vi } from "vitest"

import {
  RELAY_APP_FRAME_NAME,
  connectRelayShell,
  isRelayEmbedded,
  type RelayShellLink,
} from "./embedded"
import { enterRelayShell, leaveRelayShell } from "./testing"

afterEach(() => {
  leaveRelayShell()
  vi.useRealTimers()
})

describe("isRelayEmbedded", () => {
  it("is false in a top-level page", () => {
    expect(isRelayEmbedded()).toBe(false)
  })

  it("is true in the Shell's iframe", () => {
    enterRelayShell(null)
    expect(isRelayEmbedded()).toBe(true)
  })

  it("needs the exact frame name", () => {
    enterRelayShell(null)
    window.name = "codeg-relay-app/2"
    expect(isRelayEmbedded()).toBe(false)
    window.name = ""
    expect(isRelayEmbedded()).toBe(false)
  })

  it("is false for a top-level window that happens to carry the name", () => {
    // `window.name` survives navigations; only a framed page is the app in a
    // Shell.
    window.name = RELAY_APP_FRAME_NAME
    expect(isRelayEmbedded()).toBe(false)
  })
})

/** A Shell parent that answers the hello on the port it was given. */
function answeringParent(ack: object) {
  const ports: MessagePort[] = []
  const parent = enterRelayShell(null)
  parent.postMessage.mockImplementation(
    (_message: unknown, _origin: string, transfer: MessagePort[]) => {
      const port = transfer[0]
      ports.push(port)
      port.postMessage(ack)
    }
  )
  return { parent, ports }
}

describe("connectRelayShell", () => {
  it("says hello to the parent with a port and resolves on the ack", async () => {
    const { parent, ports } = answeringParent({
      type: "hello-ack",
      v: 1,
      hostVersion: "0.55.0",
      hostName: "studio",
    })

    const link = await connectRelayShell()

    expect(parent.postMessage).toHaveBeenCalledTimes(1)
    const [message, origin, transfer] = parent.postMessage.mock.calls[0]
    expect(message).toEqual({ type: "codeg-relay-hello", v: 1 })
    expect(origin).toBe(window.location.origin)
    expect(transfer).toHaveLength(1)
    expect(link.hostVersion).toBe("0.55.0")
    expect(link.hostName).toBe("studio")
    ports.forEach((port) => port.close())
  })

  it("is asked once and shared", async () => {
    const { parent, ports } = answeringParent({ type: "hello-ack", v: 1 })

    const [a, b] = await Promise.all([connectRelayShell(), connectRelayShell()])
    const c = await connectRelayShell()

    expect(a).toBe(b)
    expect(a).toBe(c)
    expect(parent.postMessage).toHaveBeenCalledTimes(1)
    ports.forEach((port) => port.close())
  })

  it("routes the Shell's messages by id and carries the app's", async () => {
    const { ports } = answeringParent({ type: "hello-ack", v: 1 })
    const link: RelayShellLink = await connectRelayShell()
    const shellSide = ports[0]
    const fromApp: unknown[] = []
    shellSide.addEventListener("message", (event: MessageEvent) => {
      fromApp.push(event.data)
    })
    shellSide.start()

    const first = vi.fn()
    const second = vi.fn()
    link.listen("ws-a", first)
    const stopSecond = link.listen("ws-b", second)
    stopSecond()

    shellSide.postMessage({ type: "ws-accept", id: "ws-a", protocol: null })
    shellSide.postMessage({ type: "ws-accept", id: "ws-b", protocol: null })
    // Not a contract message: ignored.
    shellSide.postMessage({ type: "something-else", id: "ws-a" })
    link.post({ type: "ws-close", id: "ws-a", code: 1000, reason: "" })

    await vi.waitFor(() => {
      expect(first).toHaveBeenCalledTimes(1)
      expect(fromApp).toHaveLength(1)
    })
    expect(first).toHaveBeenCalledWith({
      type: "ws-accept",
      id: "ws-a",
      protocol: null,
    })
    expect(second).not.toHaveBeenCalled()
    expect(fromApp[0]).toEqual({
      type: "ws-close",
      id: "ws-a",
      code: 1000,
      reason: "",
    })
    shellSide.close()
  })

  it("ignores an ack for another contract version", async () => {
    vi.useFakeTimers()
    const { ports } = answeringParent({ type: "hello-ack", v: 2 })

    const outcome = connectRelayShell().then(
      () => "resolved",
      (err: Error) => err.message
    )
    await vi.advanceTimersByTimeAsync(10_000)

    await expect(outcome).resolves.toMatch(/did not answer/)
    ports.forEach((port) => port.close())
  })

  it("fails after a timeout and asks again on the next call", async () => {
    vi.useFakeTimers()
    const parent = enterRelayShell(null)

    const first = connectRelayShell()
    const firstOutcome = first.then(
      () => "resolved",
      (err: Error) => err.message
    )
    await vi.advanceTimersByTimeAsync(9_999)
    expect(parent.postMessage).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    await expect(firstOutcome).resolves.toMatch(/did not answer/)

    const second = connectRelayShell()
    const secondOutcome = second.then(
      () => "resolved",
      (err: Error) => err.message
    )
    expect(second).not.toBe(first)
    expect(parent.postMessage).toHaveBeenCalledTimes(2)
    // Let it time out too, which closes its port.
    await vi.advanceTimersByTimeAsync(10_000)
    await expect(secondOutcome).resolves.toMatch(/did not answer/)
  })

  it("refuses outside a Shell", async () => {
    await expect(connectRelayShell()).rejects.toThrow(/relay shell/)
  })
})
