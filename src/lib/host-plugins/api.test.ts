import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { Transport } from "@/lib/transport"

interface MockTransport extends Omit<Transport, "call" | "subscribe"> {
  id: string
  call: Transport["call"] & ReturnType<typeof vi.fn>
  subscribe: Transport["subscribe"] & ReturnType<typeof vi.fn>
}

function createMockTransport(id: string): MockTransport {
  return {
    id,
    isDesktop: () => false,
    call: vi.fn() as MockTransport["call"],
    subscribe: vi.fn(async () => () => {}) as MockTransport["subscribe"],
  }
}

const transportHarness = vi.hoisted(() => ({
  current: null as Transport | null,
  activeRemoteId: null as number | null,
  listeners: new Set<() => void>(),
  switchTransport(next: Transport, remoteId: number | null = null) {
    this.current = next
    this.activeRemoteId = remoteId
    for (const listener of [...this.listeners]) {
      listener()
    }
  },
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => {
    if (!transportHarness.current) {
      throw new Error("no mock transport configured")
    }
    return transportHarness.current
  },
  getActiveRemoteConnectionId: () => transportHarness.activeRemoteId,
  onActiveTransportChange: (listener: () => void) => {
    transportHarness.listeners.add(listener)
    return () => {
      transportHarness.listeners.delete(listener)
    }
  },
}))

import {
  StaleHostError,
  __resetHostScopeForTests,
  applyHostPlugin,
  callHostPlugin,
  confirmHostPluginInstall,
  fetchHostPluginIndex,
  getReadyHostTarget,
  isStaleHostError,
  previewHostPluginInstall,
  readHostPluginSettings,
  saveHostPluginSettings,
  updateHostPlugin,
  useHostPluginActions,
} from "./index"

describe("host-plugins bound write API", () => {
  beforeEach(() => {
    transportHarness.listeners.clear()
    transportHarness.current = null
    transportHarness.activeRemoteId = null
    window.history.replaceState({}, "", "/")
    __resetHostScopeForTests()
  })

  it("blocks stale host writes with StaleHostError after A -> B switch without calling new host", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    transportHarness.current = transportA

    const capturedA = getReadyHostTarget()
    expect(capturedA).not.toBeNull()

    // Switch host A -> B
    transportHarness.switchTransport(transportB, 4)

    await expect(
      applyHostPlugin({ type: "remove", id: "demo.plugin" }, capturedA!)
    ).rejects.toThrow(StaleHostError)
    await expect(
      previewHostPluginInstall("owner/repo", "npm", undefined, capturedA!)
    ).rejects.toThrow(StaleHostError)
    await expect(
      confirmHostPluginInstall("ticket-1", capturedA!)
    ).rejects.toThrow(StaleHostError)
    await expect(updateHostPlugin("demo.plugin", capturedA!)).rejects.toThrow(
      StaleHostError
    )
    await expect(
      fetchHostPluginIndex("https://example.com/index.json", capturedA!)
    ).rejects.toThrow(StaleHostError)

    expect(transportA.call).not.toHaveBeenCalled()
    expect(transportB.call).not.toHaveBeenCalled()
  })

  it("blocks stale host writes after A -> B -> A round-trip because hostGeneration incremented", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    transportHarness.current = transportA

    const capturedBeforeSwitch = getReadyHostTarget()
    expect(capturedBeforeSwitch).not.toBeNull()

    // A -> B -> A (same Transport A reference returns, but generation changed!)
    transportHarness.switchTransport(transportB, 8)
    transportHarness.switchTransport(transportA, null)

    const capturedAfterReturn = getReadyHostTarget()
    expect(capturedAfterReturn?.transport).toBe(transportA)
    expect(capturedAfterReturn?.generation).toBeGreaterThan(
      capturedBeforeSwitch!.generation
    )

    let caught: unknown
    try {
      await confirmHostPluginInstall("old-ticket", capturedBeforeSwitch!)
    } catch (error) {
      caught = error
    }
    expect(isStaleHostError(caught)).toBe(true)
    expect(transportA.call).not.toHaveBeenCalled()
    expect(transportB.call).not.toHaveBeenCalled()

    // Fresh target for current generation succeeds on A.
    transportA.call.mockResolvedValueOnce([])
    await confirmHostPluginInstall("new-ticket", capturedAfterReturn!)
    expect(transportA.call).toHaveBeenCalledWith(
      "host_plugins_confirm_install",
      { ticket: "new-ticket" }
    )
  })

  it("blocks stale host writes when the same remoteId replaces its Transport instance", async () => {
    const transportB1 = createMockTransport("B1")
    const transportB2 = createMockTransport("B2")
    window.history.replaceState({}, "", "/?remoteConnectionId=5")
    transportHarness.current = transportB1
    transportHarness.activeRemoteId = 5

    const { result } = renderHook(() => useHostPluginActions())
    const capturedB1 = result.current.host
    expect(capturedB1?.transport).toBe(transportB1)

    act(() => {
      transportHarness.switchTransport(transportB2, 5)
    })

    expect(result.current.host?.transport).toBe(transportB2)
    expect(result.current.host?.generation).toBeGreaterThan(
      capturedB1!.generation
    )

    await expect(
      result.current.apply({ type: "install", manifest: "{}" }, capturedB1!)
    ).rejects.toThrow(StaleHostError)

    expect(transportB1.call).not.toHaveBeenCalled()
    expect(transportB2.call).not.toHaveBeenCalled()
  })

  it("rejects writes when a remote window's transport is not yet ready", async () => {
    const localShell = createMockTransport("local")
    window.history.replaceState({}, "", "/?remoteConnectionId=12")
    transportHarness.current = localShell
    transportHarness.activeRemoteId = null

    await expect(
      applyHostPlugin({ type: "remove", id: "demo" })
    ).rejects.toThrow(StaleHostError)
    expect(localShell.call).not.toHaveBeenCalled()
  })

  it("supports callHostPlugin with conversationId passthrough and host-bound settings read/save", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    transportHarness.current = transportA
    const boundA = getReadyHostTarget()!

    transportA.call.mockResolvedValueOnce({ summary: "ok" })
    await expect(
      callHostPlugin(
        "acme.p",
        "describe",
        { folderId: 5 },
        {
          host: boundA,
          conversationId: 99,
        }
      )
    ).resolves.toEqual({ summary: "ok" })
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_call", {
      pluginId: "acme.p",
      method: "describe",
      input: { folderId: 5 },
      conversationId: 99,
    })

    transportA.call.mockResolvedValueOnce({
      revision: 1,
      value: { label: "Hi" },
    })
    await expect(readHostPluginSettings("acme.p", boundA)).resolves.toEqual({
      revision: 1,
      value: { label: "Hi" },
    })
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_settings", {
      pluginId: "acme.p",
      request: { type: "read" },
    })

    transportA.call.mockResolvedValueOnce({
      revision: 2,
      value: { label: "New" },
    })
    await expect(
      saveHostPluginSettings("acme.p", 1, { label: "New" }, boundA)
    ).resolves.toEqual({ revision: 2, value: { label: "New" } })
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_settings", {
      pluginId: "acme.p",
      request: { type: "save", revision: 1, value: { label: "New" } },
    })

    // Host switch blocks stale bound calls for call/readSettings/saveSettings.
    transportHarness.switchTransport(transportB, 6)
    await expect(
      callHostPlugin("acme.p", "describe", {}, { host: boundA })
    ).rejects.toThrow(StaleHostError)
    await expect(readHostPluginSettings("acme.p", boundA)).rejects.toThrow(
      StaleHostError
    )
    await expect(
      saveHostPluginSettings("acme.p", 2, { label: "Stale" }, boundA)
    ).rejects.toThrow(StaleHostError)
    expect(transportB.call).not.toHaveBeenCalled()
  })
})
