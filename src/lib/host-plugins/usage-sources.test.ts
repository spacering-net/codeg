// @vitest-environment jsdom
import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { Transport } from "@/lib/transport"
import {
  MAX_PLUGIN_USAGE_SOURCES,
  StaleHostError,
  __resetHostScopeForTests,
  getReadyHostTarget,
  pluginUsageSourceKey,
  queryHostPluginUsage,
  selectPluginUsageSources,
  type InstalledPlugin,
  type PluginUsageQueryResult,
} from "./index"

const transportCtl = vi.hoisted(() => {
  const listeners = new Set<() => void>()
  return {
    current: null as Transport | null,
    listeners,
    emitChange() {
      for (const fn of [...listeners]) fn()
    },
  }
})

vi.mock("@/lib/transport", () => ({
  getActiveRemoteConnectionId: () => null,
  subscribeTransportChange: (listener: () => void) => {
    transportCtl.listeners.add(listener)
    return () => {
      transportCtl.listeners.delete(listener)
    }
  },
  getTransport: () => {
    if (!transportCtl.current) throw new Error("mock transport not configured")
    return transportCtl.current
  },
}))

describe("selectPluginUsageSources", () => {
  it("loads and localizes the bundled usage-demo example manifest", () => {
    const manifestPath = resolve(
      process.cwd(),
      "examples/plugins/usage-demo/codeg-plugin.json"
    )
    const manifest = JSON.parse(
      readFileSync(manifestPath, "utf8")
    ) as InstalledPlugin["manifest"]
    const plugin: InstalledPlugin = { enabled: true, manifest }

    expect(selectPluginUsageSources([plugin], "en")).toEqual([
      {
        key: pluginUsageSourceKey("codeg.usage-demo", "demo-quota"),
        pluginId: "codeg.usage-demo",
        pluginName: "Usage Demo",
        id: "demo-quota",
        title: "Demo quota",
        provider: "demo",
        method: "read-usage",
      },
    ])

    expect(selectPluginUsageSources([plugin], "zh-CN")).toEqual([
      {
        key: "codeg.usage-demo:demo-quota",
        pluginId: "codeg.usage-demo",
        pluginName: "Usage Demo",
        id: "demo-quota",
        title: "示例额度",
        provider: "demo",
        method: "read-usage",
      },
    ])
  })

  it("enforces enabled status, server.entry, declared methods, provider slug rules, and 16-source cap", () => {
    expect(MAX_PLUGIN_USAGE_SOURCES).toBe(16)

    const disabledPlugin: InstalledPlugin = {
      enabled: false,
      manifest: {
        id: "acme.disabled",
        name: "Disabled",
        version: "1.0.0",
        server: { entry: "usage.mjs", methods: ["read"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          usageSources: [{ id: "q", title: "Q", method: "read" }],
        },
      },
    }

    const mixedPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.usage",
        name: "Acme Usage",
        version: "1.0.0",
        server: { entry: "usage.mjs", methods: ["read"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          usageSources: [
            {
              id: "valid",
              title: "Valid",
              provider: "acme-ai",
              method: "read",
            },
            { id: "valid", title: "Dup", method: "read" },
            { id: "bad-method", title: "Bad", method: "other" },
            {
              id: "bad-provider",
              title: "Bad Provider",
              provider: "BAD_PROVIDER",
              method: "read",
            },
          ],
        },
      },
    }

    expect(selectPluginUsageSources([disabledPlugin, mixedPlugin])).toEqual([
      {
        key: "acme.usage:valid",
        pluginId: "acme.usage",
        pluginName: "Acme Usage",
        id: "valid",
        title: "Valid",
        provider: "acme-ai",
        method: "read",
      },
    ])

    const capped: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.capped",
        name: "Capped",
        version: "1.0.0",
        server: { entry: "usage.mjs", methods: ["read"] },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          usageSources: Array.from({ length: 20 }, (_, i) => ({
            id: `src-${i + 1}`,
            title: `Source ${i + 1}`,
            method: "read",
          })),
        },
      },
    }
    expect(selectPluginUsageSources([capped])).toHaveLength(16)
  })
})

describe("queryHostPluginUsage host binding", () => {
  beforeEach(() => {
    __resetHostScopeForTests()
    transportCtl.current = null
    transportCtl.listeners.clear()
  })

  afterEach(() => {
    __resetHostScopeForTests()
    transportCtl.current = null
    transportCtl.listeners.clear()
  })

  it("calls host_plugins_usage_query on the bound host and rejects with StaleHostError if host swaps mid-flight", async () => {
    let resolveQuery!: (result: PluginUsageQueryResult) => void
    const pending = new Promise<PluginUsageQueryResult>((res) => {
      resolveQuery = res
    })

    const hostA: Transport = {
      isDesktop: () => false,
      call: vi.fn(() => pending) as Transport["call"],
      subscribe: async () => () => {},
      onReconnect: () => () => {},
    }
    const hostB: Transport = {
      isDesktop: () => false,
      call: vi.fn(async () => ({ accounts: [] })) as Transport["call"],
      subscribe: async () => () => {},
      onReconnect: () => () => {},
    }

    transportCtl.current = hostA
    const boundA = getReadyHostTarget()
    expect(boundA).not.toBeNull()

    const queryPromise = queryHostPluginUsage(
      "codeg.usage-demo",
      "demo-quota",
      {
        locale: "en",
        host: boundA!,
      }
    )

    // Swap active host before hostA responds.
    transportCtl.current = hostB
    transportCtl.emitChange()

    resolveQuery({ accounts: [] })
    await expect(queryPromise).rejects.toBeInstanceOf(StaleHostError)

    // Reusing stale boundA target must reject immediately without calling hostA again.
    await expect(
      queryHostPluginUsage("codeg.usage-demo", "demo-quota", {
        locale: "en",
        host: boundA!,
      })
    ).rejects.toBeInstanceOf(StaleHostError)
  })
})
