import { createElement, Fragment } from "react"
import { act, render, screen, waitFor, within } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { Transport } from "@/lib/transport"

interface MockTransport extends Omit<
  Transport,
  "call" | "subscribe" | "onReconnect"
> {
  id: string
  call: Transport["call"] & ReturnType<typeof vi.fn>
  subscribe: Transport["subscribe"] & ReturnType<typeof vi.fn>
  onReconnect: NonNullable<Transport["onReconnect"]> & ReturnType<typeof vi.fn>
  emitEvent: (event: string, payload?: unknown) => void
  emitReconnect: () => void
  unsubscribeMocks: ReturnType<typeof vi.fn>[]
  reconnectUnsubMocks: ReturnType<typeof vi.fn>[]
}

function createMockTransport(id: string): MockTransport {
  const eventHandlers = new Map<string, Set<(payload: unknown) => void>>()
  const reconnectHandlers = new Set<() => void>()
  const unsubscribeMocks: ReturnType<typeof vi.fn>[] = []
  const reconnectUnsubMocks: ReturnType<typeof vi.fn>[] = []

  const transport: MockTransport = {
    id,
    isDesktop: () => false,
    call: vi.fn() as MockTransport["call"],
    subscribe: vi.fn(
      async (event: string, handler: (payload: unknown) => void) => {
        let set = eventHandlers.get(event)
        if (!set) {
          set = new Set()
          eventHandlers.set(event, set)
        }
        set.add(handler)
        const unsub = vi.fn(() => {
          eventHandlers.get(event)?.delete(handler)
        })
        unsubscribeMocks.push(unsub)
        return unsub
      }
    ) as MockTransport["subscribe"],
    onReconnect: vi.fn((cb: () => void) => {
      reconnectHandlers.add(cb)
      const unsub = vi.fn(() => {
        reconnectHandlers.delete(cb)
      })
      reconnectUnsubMocks.push(unsub)
      return unsub
    }) as MockTransport["onReconnect"],
    emitEvent(event: string, payload?: unknown) {
      for (const handler of [...(eventHandlers.get(event) ?? [])]) {
        handler(payload)
      }
    },
    emitReconnect() {
      for (const handler of [...reconnectHandlers]) {
        handler()
      }
    },
    unsubscribeMocks,
    reconnectUnsubMocks,
  }
  return transport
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
  MAX_IDLE_STORE_ENTRIES,
  __getResourceCacheSizeForTests,
  __resetHostScopeForTests,
  invalidateHostPluginsCache,
  resolvePluginHostScope,
  setHostPluginsCacheData,
  subscribePluginSettingsChanged,
  useHostPlugins,
  usePluginActivity,
  usePluginClientHtml,
  usePluginPanelText,
  usePluginSettingsRevision,
  type InstalledPlugin,
  type PluginTurn,
} from "./index"

function makePlugin(id: string, name: string): InstalledPlugin {
  return {
    enabled: true,
    manifest: {
      id,
      name,
      version: "1.0.0",
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
      },
    },
  }
}

function createDeferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function CatalogSubscriber({ index }: { index: number }) {
  const { data, hostGeneration } = useHostPlugins()
  return createElement(
    "div",
    { "data-testid": `sub-${index}`, "data-gen": hostGeneration },
    data ? data.map((item) => item.manifest.name).join(",") : "loading"
  )
}

function ActivitySubscriber({
  pluginId,
  folderId,
}: {
  pluginId: string
  folderId: number
}) {
  const { data, hostGeneration } = usePluginActivity(pluginId, folderId)
  return createElement(
    "div",
    { "data-testid": "activity", "data-gen": hostGeneration },
    data ? data.map((turn) => turn.agentType).join(",") : "loading"
  )
}

function HtmlSubscriber({
  pluginId,
  index,
}: {
  pluginId: string
  index: number
}) {
  const { data } = usePluginClientHtml(pluginId)
  return createElement(
    "div",
    { "data-testid": `html-${index}` },
    data ?? "loading"
  )
}

function PanelTextSubscriber({
  pluginId,
  method,
  folderId,
}: {
  pluginId: string
  method: string
  folderId: number
}) {
  const { data } = usePluginPanelText(pluginId, method, folderId)
  return createElement(
    "div",
    { "data-testid": "panel-text" },
    data ?? "loading"
  )
}

function SettingsRevisionSubscriber({
  pluginId,
  testId,
}: {
  pluginId?: string
  testId: string
}) {
  const revision = usePluginSettingsRevision(pluginId)
  return createElement("div", { "data-testid": testId }, String(revision))
}

describe("host-plugins store & transport scope", () => {
  beforeEach(() => {
    transportHarness.listeners.clear()
    transportHarness.current = null
    transportHarness.activeRemoteId = null
    window.history.replaceState({}, "", "/")
    __resetHostScopeForTests()
  })

  it("resolves local, ready remote, unready remote, and invalid remote scopes", () => {
    expect(resolvePluginHostScope("", null)).toEqual({
      scopeKey: "local",
      transportReady: true,
    })
    expect(resolvePluginHostScope("?remoteConnectionId=5", 5)).toEqual({
      scopeKey: "remote:5",
      transportReady: true,
    })
    expect(resolvePluginHostScope("?remoteConnectionId=5", null)).toEqual({
      scopeKey: "remote:5",
      transportReady: false,
    })
    expect(resolvePluginHostScope("?remoteConnectionId=abc", 5)).toEqual({
      scopeKey: "remote:abc",
      transportReady: false,
    })
    expect(resolvePluginHostScope("", 7)).toEqual({
      scopeKey: "remote:7",
      transportReady: true,
    })
  })

  it("deduplicates 10 concurrent useHostPlugins mounts to 1 RPC and 1 subscription, updates all on event, and unsubscribes when all unmount", async () => {
    const transportA = createMockTransport("A")
    const firstList = createDeferred<InstalledPlugin[]>()
    const secondList = createDeferred<InstalledPlugin[]>()
    let callCount = 0
    transportA.call.mockImplementation((cmd: string) => {
      if (cmd !== "host_plugins_list") throw new Error(`unexpected ${cmd}`)
      callCount += 1
      return callCount === 1 ? firstList.promise : secondList.promise
    })
    transportHarness.current = transportA

    const { unmount } = render(
      createElement(
        Fragment,
        null,
        ...Array.from({ length: 10 }, (_, i) =>
          createElement(CatalogSubscriber, { key: i, index: i })
        )
      )
    )

    // Wait for subscribe promise to settle too — must NOT trigger a 2nd RPC.
    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(transportA.call).toHaveBeenCalledTimes(1)
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_list")
    expect(transportA.subscribe).toHaveBeenCalledTimes(1)
    expect(transportA.subscribe).toHaveBeenCalledWith(
      "host-plugins://changed",
      expect.any(Function)
    )
    expect(transportA.onReconnect).toHaveBeenCalledTimes(1)

    await act(async () => {
      firstList.resolve([makePlugin("p.one", "Alpha")])
      await firstList.promise
    })

    for (let i = 0; i < 10; i += 1) {
      expect(screen.getByTestId(`sub-${i}`)).toHaveTextContent("Alpha")
    }
    // Still only 1 RPC after subscribe settled + initial read resolved.
    expect(transportA.call).toHaveBeenCalledTimes(1)

    // Broadcast a catalog change event -> single refresh updates all 10 subscribers.
    await act(async () => {
      transportA.emitEvent("host-plugins://changed")
    })
    expect(transportA.call).toHaveBeenCalledTimes(2)

    await act(async () => {
      secondList.resolve([
        makePlugin("p.one", "Alpha"),
        makePlugin("p.two", "Beta"),
      ])
      await secondList.promise
    })

    for (let i = 0; i < 10; i += 1) {
      expect(screen.getByTestId(`sub-${i}`)).toHaveTextContent("Alpha,Beta")
    }

    // Unmount all 10 subscribers -> event & reconnect subscriptions must clean up.
    unmount()
    expect(transportA.unsubscribeMocks).toHaveLength(1)
    expect(transportA.unsubscribeMocks[0]).toHaveBeenCalledTimes(1)
    expect(transportA.reconnectUnsubMocks).toHaveLength(1)
    expect(transportA.reconnectUnsubMocks[0]).toHaveBeenCalledTimes(1)
  })

  it("clears stale cache immediately across A -> B, A -> B -> A, and same remoteId transport swap", async () => {
    const transportA = createMockTransport("A")
    const transportB1 = createMockTransport("B1")
    const transportB2 = createMockTransport("B2")

    let aFetchCount = 0
    const aSecondFetch = createDeferred<InstalledPlugin[]>()
    transportA.call.mockImplementation(() => {
      aFetchCount += 1
      if (aFetchCount === 1) {
        return Promise.resolve([makePlugin("host.a", "HostA-v1")])
      }
      return aSecondFetch.promise
    })

    const b1Fetch = createDeferred<InstalledPlugin[]>()
    transportB1.call.mockReturnValue(b1Fetch.promise)

    const b2Fetch = createDeferred<InstalledPlugin[]>()
    transportB2.call.mockReturnValue(b2Fetch.promise)

    transportHarness.current = transportA
    render(createElement(CatalogSubscriber, { index: 0 }))

    await waitFor(() => {
      expect(screen.getByTestId("sub-0")).toHaveTextContent("HostA-v1")
    })
    const genA1 = Number(screen.getByTestId("sub-0").dataset.gen)

    // Switch A -> B (remoteId 5)
    act(() => {
      transportHarness.switchTransport(transportB1, 5)
    })
    // Old Host A cache must be cleared synchronously while Host B loads.
    expect(screen.getByTestId("sub-0")).toHaveTextContent("loading")
    const genB1 = Number(screen.getByTestId("sub-0").dataset.gen)
    expect(genB1).toBeGreaterThan(genA1)
    // Old transport A subscription must have been torn down.
    expect(transportA.unsubscribeMocks[0]).toHaveBeenCalledTimes(1)

    await act(async () => {
      b1Fetch.resolve([makePlugin("host.b1", "HostB1")])
      await b1Fetch.promise
    })
    expect(screen.getByTestId("sub-0")).toHaveTextContent("HostB1")

    // Replace transport under the SAME remoteConnectionId (5 -> 5)
    act(() => {
      transportHarness.switchTransport(transportB2, 5)
    })
    expect(screen.getByTestId("sub-0")).toHaveTextContent("loading")
    const genB2 = Number(screen.getByTestId("sub-0").dataset.gen)
    expect(genB2).toBeGreaterThan(genB1)

    await act(async () => {
      b2Fetch.resolve([makePlugin("host.b2", "HostB2")])
      await b2Fetch.promise
    })
    expect(screen.getByTestId("sub-0")).toHaveTextContent("HostB2")

    // Switch back to original Transport A object reference (A -> B -> A)
    act(() => {
      transportHarness.switchTransport(transportA, null)
    })
    // Must clear old A-v1 cache synchronously and increment hostGeneration.
    expect(screen.getByTestId("sub-0")).toHaveTextContent("loading")
    const genA2 = Number(screen.getByTestId("sub-0").dataset.gen)
    expect(genA2).toBeGreaterThan(genB2)

    await act(async () => {
      aSecondFetch.resolve([makePlugin("host.a", "HostA-v2")])
      await aSecondFetch.promise
    })
    expect(screen.getByTestId("sub-0")).toHaveTextContent("HostA-v2")
  })

  it("updates subscribers immediately via setHostPluginsCacheData and refreshes on invalidateHostPluginsCache", async () => {
    const transportA = createMockTransport("A")
    transportA.call
      .mockResolvedValueOnce([makePlugin("p.1", "Initial")])
      .mockResolvedValueOnce([makePlugin("p.1", "Refetched")])
    transportHarness.current = transportA

    render(createElement(CatalogSubscriber, { index: 0 }))
    await waitFor(() => {
      expect(screen.getByTestId("sub-0")).toHaveTextContent("Initial")
    })

    act(() => {
      setHostPluginsCacheData(transportA, [makePlugin("p.1", "Optimistic")])
    })
    expect(screen.getByTestId("sub-0")).toHaveTextContent("Optimistic")
    expect(transportA.call).toHaveBeenCalledTimes(1)

    await act(async () => {
      invalidateHostPluginsCache(transportA)
    })
    await waitFor(() => {
      expect(screen.getByTestId("sub-0")).toHaveTextContent("Refetched")
    })
    expect(transportA.call).toHaveBeenCalledTimes(2)
  })

  it("clears usePluginActivity data synchronously on host switch", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    const bActivity = createDeferred<PluginTurn[]>()

    transportA.call.mockResolvedValue([
      {
        timestamp: "2026-12-03T00:00:00Z",
        agentType: "claude",
        stopReason: "end_turn",
      },
    ])
    transportB.call.mockReturnValue(bActivity.promise)
    transportHarness.current = transportA

    render(
      createElement(ActivitySubscriber, { pluginId: "p.turns", folderId: 42 })
    )
    await waitFor(() => {
      expect(screen.getByTestId("activity")).toHaveTextContent("claude")
    })

    act(() => {
      transportHarness.switchTransport(transportB, 9)
    })
    expect(screen.getByTestId("activity")).toHaveTextContent("loading")

    await act(async () => {
      bActivity.resolve([
        {
          timestamp: "2026-12-03T01:00:00Z",
          agentType: "codex",
          stopReason: "completed",
        },
      ])
      await bActivity.promise
    })
    expect(screen.getByTestId("activity")).toHaveTextContent("codex")
  })

  it("deduplicates 10 concurrent usePluginClientHtml mounts to 1 RPC and refreshes all on CATALOG_CHANGED", async () => {
    const transportA = createMockTransport("A")
    const firstHtml = createDeferred<string>()
    const secondHtml = createDeferred<string>()
    let htmlCalls = 0
    transportA.call.mockImplementation((cmd: string) => {
      if (cmd !== "host_plugins_client_html") {
        throw new Error(`unexpected ${cmd}`)
      }
      htmlCalls += 1
      return htmlCalls === 1 ? firstHtml.promise : secondHtml.promise
    })
    transportHarness.current = transportA

    const { unmount } = render(
      createElement(
        Fragment,
        null,
        ...Array.from({ length: 10 }, (_, i) =>
          createElement(HtmlSubscriber, {
            key: i,
            pluginId: "acme.ui",
            index: i,
          })
        )
      )
    )

    await act(async () => {
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(transportA.call).toHaveBeenCalledTimes(1)
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_client_html", {
      pluginId: "acme.ui",
    })
    expect(transportA.subscribe).toHaveBeenCalledTimes(1)

    await act(async () => {
      firstHtml.resolve("<p>v1</p>")
      await firstHtml.promise
    })

    for (let i = 0; i < 10; i += 1) {
      expect(screen.getByTestId(`html-${i}`)).toHaveTextContent("<p>v1</p>")
    }

    // CATALOG_CHANGED invalidates and refetches HTML once for all 10 mounts.
    await act(async () => {
      transportA.emitEvent("host-plugins://changed")
    })
    expect(transportA.call).toHaveBeenCalledTimes(2)

    await act(async () => {
      secondHtml.resolve("<p>v2</p>")
      await secondHtml.promise
    })

    for (let i = 0; i < 10; i += 1) {
      expect(screen.getByTestId(`html-${i}`)).toHaveTextContent("<p>v2</p>")
    }

    unmount()
    expect(transportA.unsubscribeMocks[0]).toHaveBeenCalledTimes(1)
  })

  it("advances usePluginSettingsRevision monotonically on SETTINGS_CHANGED and resets on host switch", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    transportHarness.current = transportA

    const directEvents: unknown[] = []
    const stopDirect = subscribePluginSettingsChanged(transportA, (event) => {
      directEvents.push(event)
    })

    render(
      createElement(
        Fragment,
        null,
        createElement(SettingsRevisionSubscriber, {
          pluginId: "acme.alpha",
          testId: "rev-alpha",
        }),
        createElement(SettingsRevisionSubscriber, {
          pluginId: "acme.beta",
          testId: "rev-beta",
        }),
        createElement(SettingsRevisionSubscriber, {
          testId: "rev-all",
        })
      )
    )

    await act(async () => {
      await Promise.resolve()
    })

    expect(transportA.subscribe).toHaveBeenCalledTimes(1)
    expect(transportA.subscribe).toHaveBeenCalledWith(
      "host-plugins://settings-changed",
      expect.any(Function)
    )
    expect(screen.getByTestId("rev-alpha")).toHaveTextContent("0")
    expect(screen.getByTestId("rev-beta")).toHaveTextContent("0")
    expect(screen.getByTestId("rev-all")).toHaveTextContent("0")

    act(() => {
      transportA.emitEvent("host-plugins://settings-changed", {
        pluginId: "acme.alpha",
        revision: 3,
      })
    })
    expect(screen.getByTestId("rev-alpha")).toHaveTextContent("3")
    expect(screen.getByTestId("rev-beta")).toHaveTextContent("0")
    expect(screen.getByTestId("rev-all")).toHaveTextContent("1")
    expect(directEvents).toEqual([{ pluginId: "acme.alpha", revision: 3 }])

    act(() => {
      transportA.emitEvent("host-plugins://settings-changed", {
        pluginId: "acme.alpha",
        revision: 4,
      })
    })
    expect(screen.getByTestId("rev-alpha")).toHaveTextContent("4")
    expect(screen.getByTestId("rev-all")).toHaveTextContent("2")

    // Switch host -> revisions reset cleanly for Host B.
    act(() => {
      transportHarness.switchTransport(transportB, 11)
    })
    expect(screen.getByTestId("rev-alpha")).toHaveTextContent("0")
    expect(screen.getByTestId("rev-all")).toHaveTextContent("0")
    stopDirect()
  })

  it("loads usePluginPanelText via host_plugins_call and clears on host switch", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    const bPanel = createDeferred<string>()
    transportA.call.mockResolvedValueOnce("Summary A")
    transportB.call.mockReturnValueOnce(bPanel.promise)
    transportHarness.current = transportA

    render(
      createElement(PanelTextSubscriber, {
        pluginId: "acme.summary",
        method: "summary",
        folderId: 7,
      })
    )

    await waitFor(() => {
      expect(screen.getByTestId("panel-text")).toHaveTextContent("Summary A")
    })
    expect(transportA.call).toHaveBeenCalledWith("host_plugins_call", {
      pluginId: "acme.summary",
      method: "summary",
      folderId: 7,
      input: { folderId: 7 },
    })

    act(() => {
      transportHarness.switchTransport(transportB, 2)
    })
    expect(screen.getByTestId("panel-text")).toHaveTextContent("loading")

    await act(async () => {
      bPanel.resolve("Summary B")
      await bPanel.promise
    })
    expect(screen.getByTestId("panel-text")).toHaveTextContent("Summary B")
  })

  it("evicts idle resource cache entries beyond MAX_IDLE_STORE_ENTRIES while retaining active subscribers", async () => {
    const transport = createMockTransport("lru-eviction")
    transport.call.mockImplementation(async (cmd: string, args: unknown) => {
      if (cmd === "host_plugins_call") {
        const input = (args as { input?: { folderId?: number } })?.input
        return `Summary #${input?.folderId ?? 0}`
      }
      return []
    })
    transportHarness.switchTransport(transport, null)

    const pinned = render(
      createElement(PanelTextSubscriber, {
        pluginId: "acme.lru",
        method: "summary",
        folderId: 9999,
      })
    )
    await waitFor(() => {
      expect(screen.getByTestId("panel-text")).toHaveTextContent(
        "Summary #9999"
      )
    })

    const totalTransient = MAX_IDLE_STORE_ENTRIES + 12
    for (let i = 1; i <= totalTransient; i += 1) {
      const view = render(
        createElement(PanelTextSubscriber, {
          pluginId: "acme.lru",
          method: "summary",
          folderId: i,
        })
      )
      await waitFor(() => {
        expect(
          within(view.container).getByTestId("panel-text")
        ).toHaveTextContent(`Summary #${i}`)
      })
      view.unmount()
    }

    // Active entry + at most MAX_IDLE_STORE_ENTRIES idle entries remain cached.
    expect(__getResourceCacheSizeForTests(transport)).toBeLessThanOrEqual(
      MAX_IDLE_STORE_ENTRIES + 1
    )

    pinned.unmount()
  })

  it("evicts idle resource cache entries after delayed in-flight fetches settle (P2)", async () => {
    const transport = createMockTransport("lru-delayed-eviction")
    const pending: Array<{
      folderId: number
      resolve: (value: string) => void
    }> = []
    transport.call.mockImplementation((cmd: string, args: unknown) => {
      if (cmd === "host_plugins_call") {
        const folderId =
          (args as { input?: { folderId?: number } })?.input?.folderId ?? 0
        return new Promise<string>((resolve) => {
          pending.push({ folderId, resolve })
        })
      }
      return Promise.resolve([])
    })
    transportHarness.switchTransport(transport, null)

    const totalDelayed = MAX_IDLE_STORE_ENTRIES + 14
    const mountedViews: Array<ReturnType<typeof render>> = []
    for (let i = 1; i <= totalDelayed; i += 1) {
      mountedViews.push(
        render(
          createElement(PanelTextSubscriber, {
            pluginId: "acme.delayed-lru",
            method: "summary",
            folderId: i,
          })
        )
      )
    }

    await waitFor(() => {
      expect(pending).toHaveLength(totalDelayed)
    })

    // Unmount all subscribers BEFORE any in-flight request resolves so eviction
    // MUST run in `.finally()` when the delayed fetches settle.
    for (const view of mountedViews) {
      view.unmount()
    }
    expect(__getResourceCacheSizeForTests(transport)).toBe(totalDelayed)

    await act(async () => {
      for (const req of pending) {
        req.resolve(`Delayed #${req.folderId}`)
      }
    })

    await waitFor(() => {
      expect(__getResourceCacheSizeForTests(transport)).toBeLessThanOrEqual(
        MAX_IDLE_STORE_ENTRIES
      )
    })
  })
})
