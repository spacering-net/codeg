import { afterEach, describe, expect, it } from "vitest"

import { SHELL_FEATURE_HTTP } from "./embedded"
import {
  SHELL_HTTP_MIN_TIMEOUT_MS,
  shellHttp,
  shellHttpLink,
  wantsShellHttp,
} from "./shell-http"
import { FakeShellLink, enterRelayShell, leaveRelayShell } from "./testing"

afterEach(() => {
  leaveRelayShell()
})

function bytes(text: string): ArrayBuffer {
  const encoded = new TextEncoder().encode(text)
  const out = new ArrayBuffer(encoded.byteLength)
  new Uint8Array(out).set(encoded)
  return out
}

function request(signal?: AbortSignal) {
  return {
    method: "POST",
    path: "/api/long_call?x=1",
    headers: [["content-type", "application/json"]] as [string, string][],
    body: '{"a":1}',
    signal,
  }
}

describe("wantsShellHttp", () => {
  it("only inside the Shell, only for calls allowed longer than the bound", () => {
    expect(wantsShellHttp(30 * 60_000)).toBe(false)
    enterRelayShell(new FakeShellLink())
    expect(wantsShellHttp(30 * 60_000)).toBe(true)
    expect(wantsShellHttp(SHELL_HTTP_MIN_TIMEOUT_MS)).toBe(false)
    expect(wantsShellHttp(60_000)).toBe(false)
  })
})

describe("shellHttpLink", () => {
  it("is the port only when the Shell lists the feature", async () => {
    const link = new FakeShellLink()
    enterRelayShell(link)
    expect(await shellHttpLink()).toBeNull()
    link.features.add(SHELL_FEATURE_HTTP)
    expect(await shellHttpLink()).toBe(link)
  })

  it("is null outside a Shell", async () => {
    expect(await shellHttpLink()).toBeNull()
  })
})

describe("shellHttp", () => {
  it("posts the request and resolves with the Host's response", async () => {
    const link = new FakeShellLink()
    const pending = shellHttp(link, request())
    const [sent] = link.posted("http")
    expect(sent).toMatchObject({
      method: "POST",
      path: "/api/long_call",
      query: "x=1",
      headers: [["content-type", "application/json"]],
    })
    expect(new TextDecoder().decode(sent.body as ArrayBuffer)).toBe('{"a":1}')

    link.deliver({
      type: "http-done",
      id: sent.id,
      status: 200,
      headers: [["content-type", "application/json"]],
      body: bytes('{"ok":true}'),
    })
    const response = await pending
    expect(response.status).toBe(200)
    expect(response.headers.get("content-type")).toBe("application/json")
    expect(await response.text()).toBe('{"ok":true}')
    expect(link.isListening(sent.id)).toBe(false)
  })

  it("passes error statuses through like fetch", async () => {
    const link = new FakeShellLink()
    const pending = shellHttp(link, request())
    const [sent] = link.posted("http")
    link.deliver({
      type: "http-done",
      id: sent.id,
      status: 500,
      headers: [],
      body: bytes('{"code":"boom"}'),
    })
    const response = await pending
    expect(response.ok).toBe(false)
    expect(await response.json()).toEqual({ code: "boom" })
  })

  it("gives a null-body status no body", async () => {
    const link = new FakeShellLink()
    const pending = shellHttp(link, request())
    const [sent] = link.posted("http")
    link.deliver({
      type: "http-done",
      id: sent.id,
      status: 204,
      headers: [],
      body: bytes("ignored"),
    })
    expect((await pending).status).toBe(204)
  })

  it("rejects like a failed fetch when the tunnel fails", async () => {
    const link = new FakeShellLink()
    const pending = shellHttp(link, request())
    const [sent] = link.posted("http")
    link.deliver({
      type: "http-error",
      id: sent.id,
      code: "tunnel",
      message: "lost",
    })
    await expect(pending).rejects.toBeInstanceOf(TypeError)
  })

  it("answers an oversized body with the worker's 413", async () => {
    const link = new FakeShellLink()
    const pending = shellHttp(link, request())
    const [sent] = link.posted("http")
    link.deliver({
      type: "http-error",
      id: sent.id,
      code: "too_large",
      message: "too big",
    })
    const response = await pending
    expect(response.status).toBe(413)
    expect(response.headers.get("x-codeg-relay")).toBe("too-large")
  })

  it("cancels in the Shell and rejects with an AbortError", async () => {
    const link = new FakeShellLink()
    const controller = new AbortController()
    const pending = shellHttp(link, request(controller.signal))
    const [sent] = link.posted("http")
    controller.abort()
    await expect(pending).rejects.toMatchObject({ name: "AbortError" })
    expect(link.posted("http-cancel")).toEqual([
      { type: "http-cancel", id: sent.id },
    ])
    expect(link.isListening(sent.id)).toBe(false)
  })

  it("sends nothing when already aborted", async () => {
    const link = new FakeShellLink()
    const controller = new AbortController()
    controller.abort()
    await expect(
      shellHttp(link, request(controller.signal))
    ).rejects.toMatchObject({ name: "AbortError" })
    expect(link.sent).toHaveLength(0)
  })
})

describe("abandoning on pagehide", () => {
  it("cancels every request in flight and fails it like a dropped fetch", async () => {
    const link = new FakeShellLink()
    const first = shellHttp(link, request()).catch((e: unknown) => e)
    const second = shellHttp(link, request()).catch((e: unknown) => e)
    const done = shellHttp(link, request())
    const ids = link.posted("http").map((m) => m.id)
    link.deliver({
      type: "http-done",
      id: ids[2],
      status: 200,
      headers: [],
      body: null,
    })
    await done

    window.dispatchEvent(new Event("pagehide"))

    expect(await first).toBeInstanceOf(TypeError)
    expect(await second).toBeInstanceOf(TypeError)
    expect(link.posted("http-cancel")).toEqual([
      { type: "http-cancel", id: ids[0] },
      { type: "http-cancel", id: ids[1] },
    ])
    expect(link.isListening(ids[0])).toBe(false)

    // Nothing left to drop.
    window.dispatchEvent(new Event("pagehide"))
    expect(link.posted("http-cancel")).toHaveLength(2)
  })
})
