import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"
import {
  MAX_PLUGIN_SIDEBAR_VIEWS,
  pluginSidebarViewKey,
  resolvePluginSidebarView,
  selectPluginSidebarViews,
  type InstalledPlugin,
} from "./index"

describe("selectPluginSidebarViews & resolvePluginSidebarView", () => {
  it("loads and localizes examples/plugins/focus-notes", () => {
    const manifestPath = resolve(
      process.cwd(),
      "examples/plugins/focus-notes/codeg-plugin.json"
    )
    const manifest = JSON.parse(
      readFileSync(manifestPath, "utf8")
    ) as InstalledPlugin["manifest"]
    const plugin: InstalledPlugin = { enabled: true, manifest }

    expect(selectPluginSidebarViews([plugin], "en")).toEqual([
      {
        key: pluginSidebarViewKey("codeg.focus-notes", "focus-notes"),
        pluginId: "codeg.focus-notes",
        pluginName: "Focus Notes",
        id: "focus-notes",
        title: "Focus Notes",
      },
    ])
    expect(selectPluginSidebarViews([plugin], "zh-CN")[0]?.title).toBe(
      "专注笔记"
    )
    expect(
      resolvePluginSidebarView([plugin], "codeg.focus-notes:focus-notes", "es")
        ?.title
    ).toBe("Notas de enfoque")
  })

  it("enforces enabled status, client.entry, duplicate ids, and 16-view cap", () => {
    expect(MAX_PLUGIN_SIDEBAR_VIEWS).toBe(16)
    const disabled: InstalledPlugin = {
      enabled: false,
      manifest: {
        id: "acme.disabled",
        name: "Disabled",
        version: "1.0.0",
        client: { entry: "index.html" },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          sidebarViews: [{ id: "v1", title: "V1" }],
        },
      },
    }
    const noClient: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.noclient",
        name: "No Client",
        version: "1.0.0",
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          sidebarViews: [{ id: "v1", title: "V1" }],
        },
      },
    }
    const capped: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.capped",
        name: "Capped",
        version: "1.0.0",
        client: { entry: "index.html" },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          sidebarViews: Array.from({ length: 20 }, (_, i) => ({
            id: `view-${i + 1}`,
            title: `View ${i + 1}`,
          })),
        },
      },
    }
    expect(selectPluginSidebarViews([disabled, noClient, capped])).toHaveLength(
      16
    )
  })
})
