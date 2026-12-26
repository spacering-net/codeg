import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  desktop: false,
  call: vi.fn(),
  subscribe: vi.fn(),
  openAppPath: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  isDesktop: () => h.desktop,
  getShellTransport: () => ({ call: h.call, subscribe: h.subscribe }),
}))
vi.mock("@/lib/relay/open-app-path", () => ({ openAppPath: h.openAppPath }))
vi.mock("@/lib/mobile-ui", () => ({ homeRoute: () => "/workspace" }))

import { workspaceRequest } from "./workspace-request"

const spec = {
  channel: "test:request",
  command: "open_it",
  event: "workspace://it",
  field: "agentType",
  param: "it",
  accept: (value: unknown) =>
    typeof value === "string" && /^[a-z]+$/.test(value) ? value : null,
}

/** The other tabs of the browser: whoever listens on the channel. */
class Channel {
  static open: Channel[] = []
  onmessage: ((e: { data: unknown }) => void) | null = null
  constructor(readonly name: string) {
    Channel.open.push(this)
  }
  postMessage(data: unknown) {
    for (const other of [...Channel.open]) {
      if (other !== this && other.name === this.name)
        other.onmessage?.({ data })
    }
  }
  close() {
    Channel.open = Channel.open.filter((other) => other !== this)
  }
}

beforeEach(() => {
  h.desktop = false
  h.call.mockReset().mockResolvedValue(undefined)
  h.subscribe.mockReset()
  h.openAppPath.mockReset()
  Channel.open = []
  vi.stubGlobal("BroadcastChannel", Channel)
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  window.history.replaceState(null, "", "/")
})

describe("workspaceRequest", () => {
  it("is taken by the workspace in the same page", async () => {
    const request = workspaceRequest(spec)
    const asked = vi.fn()
    const stop = request.listen(asked)
    await request.send("codex")
    expect(asked).toHaveBeenCalledWith("codex")
    expect(h.openAppPath).not.toHaveBeenCalled()
    stop()
    expect(Channel.open).toEqual([])
  })

  it("is taken by an open workspace tab, which answers", async () => {
    const asked = vi.fn()
    // Two pages: each has its own copy of the module.
    workspaceRequest(spec).listen(asked)
    await workspaceRequest(spec).send("codex")
    expect(asked).toHaveBeenCalledWith("codex")
    expect(h.openAppPath).not.toHaveBeenCalled()
  })

  it("opens a workspace when none answers", async () => {
    vi.useFakeTimers()
    const sending = workspaceRequest(spec).send("codex")
    await vi.runAllTimersAsync()
    await sending
    expect(h.openAppPath).toHaveBeenCalledWith("/workspace?it=codex", "_blank")
  })

  it("goes through the backend on the desktop", async () => {
    h.desktop = true
    let deliver: (payload: unknown) => void = () => {}
    const off = vi.fn()
    h.subscribe.mockImplementation(
      async (_event: string, handler: (payload: unknown) => void) => {
        deliver = handler
        return off
      }
    )
    await workspaceRequest(spec).send("codex")
    expect(h.call).toHaveBeenCalledWith("open_it", { agentType: "codex" })

    const asked = vi.fn()
    const stop = workspaceRequest(spec).listen(asked)
    expect(h.subscribe).toHaveBeenCalledWith(
      "workspace://it",
      expect.anything()
    )
    await Promise.resolve()
    deliver({ agentType: "codex" })
    deliver({ agentType: "../x" })
    deliver(null)
    expect(asked.mock.calls).toEqual([["codex"]])
    stop()
    expect(off).toHaveBeenCalled()
  })

  it("takes the value out of the workspace's address, once", () => {
    const request = workspaceRequest(spec)
    window.history.replaceState(null, "", "/workspace?it=codex&x=1#y")
    expect(request.takeFromAddress()).toBe("codex")
    expect(window.location.search).toBe("?x=1")
    expect(window.location.hash).toBe("#y")
    expect(request.takeFromAddress()).toBeNull()
    window.history.replaceState(null, "", "/workspace?it=%2F")
    expect(request.takeFromAddress()).toBeNull()
    expect(window.location.search).toBe("")
  })
})
