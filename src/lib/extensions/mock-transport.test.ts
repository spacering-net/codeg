import { describe, expect, it } from "vitest"

import {
  createDeltaSequencer,
  createMockTransport,
  currentMockTransport,
  mockTransportModule,
} from "./mock-transport"

describe("mock-transport", () => {
  it("records calls and answers by value, by function and once", async () => {
    const backend = createMockTransport()
    backend.answer("extensions_list", [])
    backend.answerOnce("extensions_list", [{ instance: "acme.board" }])
    backend.answer("extensions_get", (args: Record<string, unknown>) => ({
      echoed: args.instance,
    }))
    expect(await backend.call("extensions_list")).toEqual([
      { instance: "acme.board" },
    ])
    expect(await backend.call("extensions_list")).toEqual([])
    expect(
      await backend.call("extensions_get", { instance: "acme.board" })
    ).toEqual({ echoed: "acme.board" })
    expect(backend.commands()).toEqual([
      "extensions_list",
      "extensions_list",
      "extensions_get",
    ])
    expect(backend.lastCall("extensions_get")?.args).toEqual({
      instance: "acme.board",
    })
  })

  it("copies answers so the code under test cannot change a fixture", async () => {
    const backend = createMockTransport()
    const fixture = { rows: [1] }
    backend.answer("x", fixture)
    const answer = await backend.call<{ rows: number[] }>("x")
    answer.rows.push(2)
    expect(fixture.rows).toEqual([1])
  })

  it("rejects with the raw error, and when nothing is preset", async () => {
    const backend = createMockTransport()
    backend.failOnce("extensions_list", "Command extensions_list not found")
    await expect(backend.call("extensions_list")).rejects.toBe(
      "Command extensions_list not found"
    )
    await expect(backend.call("extensions_list")).rejects.toThrow(
      "no answer for extensions_list"
    )
  })

  it("holds a deferred answer until the test settles it", async () => {
    const backend = createMockTransport()
    const first = backend.defer("extensions_contributions")
    const second = backend.defer("extensions_contributions")
    const a = backend.call("extensions_contributions")
    const b = backend.call("extensions_contributions")
    expect(first.called).toBe(true)
    second.resolve("second")
    first.reject(new Error("first failed"))
    await expect(b).resolves.toBe("second")
    await expect(a).rejects.toThrow("first failed")
  })

  it("delivers events to live handlers only", async () => {
    const backend = createMockTransport()
    const seen: unknown[] = []
    const off = await backend.subscribe("extensions://changed", (p) => {
      seen.push(p)
    })
    backend.emitChanged({ generation: "g", seq: 1 })
    off()
    backend.emitChanged({ generation: "g", seq: 2 })
    expect(seen).toEqual([{ generation: "g", seq: 1 }])
    expect(backend.listenerCount("extensions://changed")).toBe(0)
  })

  it("holds subscriptions until released", async () => {
    const backend = createMockTransport({ holdSubscriptions: true })
    const seen: unknown[] = []
    let live = false
    const pending = backend
      .subscribe("extensions://delta", (p) => seen.push(p))
      .then((off) => {
        live = true
        return off
      })
    backend.emit("extensions://delta", "early")
    await Promise.resolve()
    expect(live).toBe(false)
    backend.releaseSubscriptions()
    await pending
    backend.emit("extensions://delta", "late")
    expect(seen).toEqual(["late"])
  })

  it("fires reconnect callbacks until removed", () => {
    const backend = createMockTransport()
    let count = 0
    const off = backend.onReconnect(() => {
      count += 1
    })
    backend.reconnect()
    off()
    backend.reconnect()
    expect(count).toBe(1)
  })

  it("numbers deltas like the backend", () => {
    const seq = createDeltaSequencer("g1", 40)
    const a = seq.next("acme.jira", {
      kind: "activation",
      change: "invalidated",
      reason: "disabled",
    })
    seq.skip()
    const b = seq.next("acme.jira", { kind: "activation", change: "enabled" })
    expect([a.seq, b.seq]).toEqual([41, 43])
    expect(b.generation).toBe("g1")
  })

  it("stands in for @/lib/transport in each mode", () => {
    const backend = createMockTransport({ mode: "remote" })
    const transport = mockTransportModule() as {
      getTransport: () => unknown
      isDesktop: () => boolean
      getActiveRemoteConnectionId: () => number | null
      isRemoteDesktopMode: () => boolean
    }
    expect(currentMockTransport()).toBe(backend)
    expect(transport.getTransport()).toBe(backend)
    expect(transport.isDesktop()).toBe(true)
    expect(transport.getActiveRemoteConnectionId()).toBe(1)
    backend.mode = "web"
    expect(transport.isDesktop()).toBe(false)
    expect(transport.isRemoteDesktopMode()).toBe(false)
  })
})
