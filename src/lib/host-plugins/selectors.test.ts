import { describe, expect, it, vi } from "vitest"
import {
  executePluginUiAction,
  getPluginServerMethodNames,
  hostPluginSessionScopeKey,
  pluginClientSurfaceKey,
  resolvePluginCapabilities,
  resolvePluginHostSurface,
  resolvePluginScreen,
  resolvePluginText,
  selectPluginAttachmentSources,
  selectPluginClientSurfaces,
  selectPluginCommands,
  selectPluginComposerPills,
  selectPluginHeaderActions,
  selectPluginInputActivities,
  selectPluginNewWorkspaceItems,
  selectPluginScreens,
  selectPluginSessionActions,
  selectPluginSidebarItems,
  selectPluginSlashCommands,
  selectPluginThemes,
  selectPluginTimelineTransformers,
  selectPluginUsageSources,
  selectPluginWorkspaceRowBadges,
  validatePluginComposerInsertPayload,
  type InstalledPlugin,
} from "./index"

function makePlugin(
  overrides: Partial<InstalledPlugin> & {
    id: string
    name?: string
    clientEntry?: string | null
    clientSurfaces?: InstalledPlugin["manifest"]["contributes"]["clientSurfaces"]
  }
): InstalledPlugin {
  return {
    enabled: overrides.enabled ?? true,
    manifest: {
      id: overrides.id,
      name: overrides.name ?? overrides.id,
      version: "1.0.0",
      client:
        overrides.clientEntry === null
          ? undefined
          : { entry: overrides.clientEntry ?? "index.html" },
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        clientSurfaces: overrides.clientSurfaces,
      },
    },
  }
}

describe("selectPluginClientSurfaces", () => {
  it("selects only enabled plugins with client.entry matching the requested slot", () => {
    const plugins: InstalledPlugin[] = [
      makePlugin({
        id: "alpha",
        name: "Alpha Plugin",
        enabled: true,
        clientEntry: "ui.html",
        clientSurfaces: [
          { id: "hdr", title: "Session Inspector", slot: "sessionHeader" },
          { id: "cmp", title: "Prompt Helper", slot: "composer" },
        ],
      }),
      makePlugin({
        id: "disabled-plugin",
        enabled: false,
        clientEntry: "ui.html",
        clientSurfaces: [
          { id: "hdr", title: "Hidden Disabled", slot: "sessionHeader" },
        ],
      }),
      makePlugin({
        id: "no-client-entry",
        enabled: true,
        clientEntry: null,
        clientSurfaces: [
          { id: "hdr", title: "Hidden No Entry", slot: "sessionHeader" },
          { id: "cmp", title: "Hidden Composer", slot: "composer" },
        ],
      }),
      makePlugin({
        id: "blank-client-entry",
        enabled: true,
        clientEntry: "   ",
        clientSurfaces: [
          { id: "hdr", title: "Blank Entry", slot: "sessionHeader" },
        ],
      }),
      makePlugin({
        id: "beta",
        name: "Beta Plugin",
        enabled: true,
        clientEntry: "beta.html",
        clientSurfaces: [
          { id: "tools", title: "Context Picker", slot: "composer" },
        ],
      }),
    ]

    expect(selectPluginClientSurfaces(plugins, "sessionHeader")).toEqual([
      {
        key: "alpha:hdr",
        pluginId: "alpha",
        pluginName: "Alpha Plugin",
        id: "hdr",
        title: "Session Inspector",
        slot: "sessionHeader",
      },
    ])

    expect(selectPluginClientSurfaces(plugins, "composer")).toEqual([
      {
        key: "alpha:cmp",
        pluginId: "alpha",
        pluginName: "Alpha Plugin",
        id: "cmp",
        title: "Prompt Helper",
        slot: "composer",
      },
      {
        key: "beta:tools",
        pluginId: "beta",
        pluginName: "Beta Plugin",
        id: "tools",
        title: "Context Picker",
        slot: "composer",
      },
    ])
  })

  it("deduplicates duplicate surface ids within a plugin and skips blank ids or titles", () => {
    const plugins: InstalledPlugin[] = [
      makePlugin({
        id: "dup",
        name: "Dup",
        clientSurfaces: [
          { id: "one", title: "First", slot: "composer" },
          { id: "one", title: "Duplicate", slot: "composer" },
          { id: "  ", title: "Missing ID", slot: "composer" },
          { id: "two", title: "   ", slot: "composer" },
        ],
      }),
    ]

    expect(selectPluginClientSurfaces(plugins, "composer")).toEqual([
      {
        key: pluginClientSurfaceKey("dup", "one"),
        pluginId: "dup",
        pluginName: "Dup",
        id: "one",
        title: "First",
        slot: "composer",
      },
    ])
  })

  it("handles undefined or empty catalogs", () => {
    expect(selectPluginClientSurfaces(undefined, "sessionHeader")).toEqual([])
    expect(selectPluginClientSurfaces([], "composer")).toEqual([])
  })
})

describe("hostPluginSessionScopeKey", () => {
  it("distinguishes workspace, persisted conversation, and draft session keys", () => {
    const a = hostPluginSessionScopeKey({
      folderId: 1,
      conversationId: 10,
      sessionKey: "tab-1",
    })
    const b = hostPluginSessionScopeKey({
      folderId: 2,
      conversationId: 10,
      sessionKey: "tab-1",
    })
    const c = hostPluginSessionScopeKey({
      folderId: 1,
      conversationId: null,
      sessionKey: "tab-1",
    })
    const d = hostPluginSessionScopeKey({
      folderId: null,
      conversationId: null,
      sessionKey: "tab-2",
    })

    expect(new Set([a, b, c, d]).size).toBe(4)
  })
})

describe("executePluginUiAction", () => {
  it("dispatches openWorkspacePanel, openScreen, callMethod, insertText, and openClientSurface", async () => {
    const openWorkspacePanel = vi.fn()
    const openScreen = vi.fn()
    const callMethod = vi.fn()
    const insertText = vi.fn()
    const openClientSurface = vi.fn()

    const handlers = {
      pluginId: "acme.demo",
      openWorkspacePanel,
      openScreen,
      callMethod,
      insertText,
      openClientSurface,
    }

    expect(
      await executePluginUiAction(
        { type: "openWorkspacePanel", panelId: "inspect" },
        handlers
      )
    ).toBe(true)
    expect(openWorkspacePanel).toHaveBeenCalledWith("acme.demo:inspect")

    expect(
      await executePluginUiAction(
        { type: "openScreen", screenId: "home" },
        handlers
      )
    ).toBe(true)
    expect(openScreen).toHaveBeenCalledWith("acme.demo:home")

    expect(
      await executePluginUiAction(
        { type: "callMethod", method: "run", input: { ok: 1 } },
        handlers
      )
    ).toBe(true)
    expect(callMethod).toHaveBeenCalledWith("acme.demo", "run", { ok: 1 })

    expect(
      await executePluginUiAction(
        { type: "insertText", text: "hello" },
        handlers
      )
    ).toBe(true)
    expect(insertText).toHaveBeenCalledWith("hello")

    expect(
      await executePluginUiAction(
        { type: "openClientSurface", surfaceId: "draft" },
        handlers
      )
    ).toBe(true)
    expect(openClientSurface).toHaveBeenCalledWith("acme.demo:draft")
  })
})

describe("Wave 1B localization, themes, screens, sidebar items & composer validation", () => {
  it("resolves exact locale > base language > fallback in resolvePluginText", () => {
    const translations = { es: "Notas", "zh-CN": "工作区备注", zh: "中文" }
    expect(resolvePluginText("Notes", translations, "zh-CN")).toBe("工作区备注")
    expect(resolvePluginText("Notes", translations, "zh_cn")).toBe("工作区备注")
    expect(resolvePluginText("Notes", translations, "zh-TW")).toBe("中文")
    expect(resolvePluginText("Notes", translations, "es-MX")).toBe("Notas")
    expect(resolvePluginText("Notes", translations, "fr")).toBe("Notes")
  })

  it("selects valid plugin themes and rejects invalid hex colors or empty palettes", () => {
    const plugins: InstalledPlugin[] = [
      {
        enabled: true,
        manifest: {
          id: "acme.theme",
          name: "Juniper",
          nameTranslations: { "zh-CN": "杜松" },
          version: "1.0.0",
          contributes: {
            workspacePanels: [],
            commands: [],
            hooks: [],
            themes: [
              {
                id: "juniper",
                title: "Juniper",
                titleTranslations: { "zh-CN": "杜松主题" },
                light: { primary: "#2f6f4e" },
                dark: { primary: "#4ca678" },
              },
              {
                id: "bad-color",
                title: "Broken",
                light: { primary: "red" },
              },
              {
                id: "empty",
                title: "Empty",
              },
            ],
          },
        },
      },
    ]

    expect(selectPluginThemes(plugins, "zh-CN")).toEqual([
      {
        key: "acme.theme:juniper",
        pluginId: "acme.theme",
        pluginName: "杜松",
        id: "juniper",
        title: "杜松主题",
        light: { primary: "#2f6f4e" },
        dark: { primary: "#4ca678" },
      },
    ])
  })

  it("selects plugin screens, sidebar items scoped to same-plugin screens, and host surfaces", () => {
    const plugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.nav",
        name: "Navigation",
        version: "1.0.0",
        client: { entry: "nav.html" },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
          pluginDetail: { id: "about", title: "About Nav" },
          screens: [
            { id: "overview", title: "Overview" },
            { id: "help", title: "Help" },
          ],
          sidebarItems: [
            {
              id: "open-overview",
              title: "Open Overview",
              placement: "header",
              screenId: "overview",
            },
            {
              id: "open-help",
              title: "Open Help",
              placement: "footer",
              screenId: "help",
            },
            {
              id: "broken-target",
              title: "Broken",
              placement: "header",
              screenId: "missing",
            },
          ],
        },
      },
    }

    expect(selectPluginScreens([plugin])).toHaveLength(2)
    expect(resolvePluginScreen([plugin], "acme.nav", "overview")?.title).toBe(
      "Overview"
    )
    expect(selectPluginSidebarItems([plugin], "header")).toHaveLength(1)
    expect(selectPluginSidebarItems([plugin], "footer")).toHaveLength(1)
    expect(resolvePluginHostSurface(plugin, "pluginDetail")).toEqual({
      id: "about",
      title: "About Nav",
    })
  })

  it("validates composer insert payloads (CRLF normalization, non-empty, no NUL, 16 KiB limit)", () => {
    expect(
      validatePluginComposerInsertPayload({
        type: "insertText",
        text: "a\r\nb\rc",
      })
    ).toBe("a\nb\nc")
    expect(() =>
      validatePluginComposerInsertPayload({ type: "insertText", text: "" })
    ).toThrow(/non-empty/)
    expect(() =>
      validatePluginComposerInsertPayload({
        type: "insertText",
        text: "bad\0text",
      })
    ).toThrow(/control/)
    expect(() =>
      validatePluginComposerInsertPayload({
        type: "insertText",
        text: "a".repeat(16 * 1024 + 1),
      })
    ).toThrow(/16 KiB/)
  })
})

describe("P1-1 structured server.methods object support across selectors", () => {
  it("extracts method names from string, { name }, { method }, and { id } entries across all 10 selectors", () => {
    const plugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        id: "acme.structured",
        name: "Structured Methods Plugin",
        version: "1.0.0",
        client: { entry: "ui.html" },
        server: {
          entry: "server.js",
          methods: [
            "plain.method",
            {
              name: "timeline.transform",
              inputSchema: { type: "object" },
            },
            {
              method: "usage.query",
              outputSchema: { type: "object" },
            },
            {
              name: "workspace.item",
              inputSchema: { type: "object" },
            },
            {
              method: "workspace.options",
            },
            {
              method: "composer.pill",
            },
            {
              name: "composer.activity",
            },
            {
              id: "session.act",
            },
            {
              method: "badges.resolve",
            },
            {
              name: "slash.run",
            },
            {
              method: "header.run",
            },
            {
              name: "cmd.run",
            },
            {
              method: "attach.search",
            },
          ],
        },
        contributes: {
          workspacePanels: [],
          commands: [
            {
              id: "cmd1",
              title: "Run Structured Cmd",
              action: {
                type: "callMethod",
                method: "cmd.run",
              },
            },
          ],
          hooks: [],
          timelineRenderers: [
            {
              kind: "structured-card",
              version: 1,
              title: "Structured Card",
            },
          ],
          timelineTransformers: [
            {
              id: "tx1",
              itemType: "tool_call",
              rendererKind: "structured-card",
              rendererVersion: 1,
              method: "timeline.transform",
            },
          ],
          usageSources: [
            {
              id: "u1",
              title: "Structured Usage",
              method: "usage.query",
            },
          ],
          newWorkspaceItems: [
            {
              id: "nw1",
              title: "Template",
              control: {
                type: "select",
                optionsMethod: "workspace.options",
              },
            },
          ],
          composerPills: [
            {
              id: "pill1",
              title: "Quick",
              action: {
                type: "callMethod",
                method: "composer.pill",
              },
            },
          ],
          inputActivities: [
            {
              id: "act1",
              title: "Activity",
              method: "composer.activity",
            },
          ],
          sessionActions: [
            {
              id: "sa1",
              title: "Inspect",
              action: {
                type: "callMethod",
                method: "session.act",
              },
            },
          ],
          workspaceRowBadges: [
            {
              id: "b1",
              title: "Badges",
              method: "badges.resolve",
            },
          ],
          slashCommands: [
            {
              name: "struct",
              description: "Structured slash",
              scope: "session",
              method: "slash.run",
            },
          ],
          headerActions: [
            {
              id: "h1",
              title: "Header Action",
              action: {
                type: "callMethod",
                method: "header.run",
              },
            },
          ],
          attachmentSources: [
            {
              id: "a1",
              title: "Attachments",
              method: "attach.search",
            },
          ],
        },
      },
    }

    const methodNames = getPluginServerMethodNames(plugin.manifest)
    expect(methodNames).toContain("plain.method")
    expect(methodNames).toContain("timeline.transform")
    expect(methodNames).toContain("usage.query")
    expect(methodNames).toContain("session.act")

    const capabilities = resolvePluginCapabilities(undefined, plugin.manifest)
    expect(capabilities.serverMethods).toContain("timeline.transform")
    expect(capabilities.serverMethods).toContain("usage.query")
    expect(capabilities.serverMethods).toContain("session.act")

    expect(selectPluginTimelineTransformers([plugin])).toHaveLength(1)
    expect(selectPluginUsageSources([plugin])).toHaveLength(1)
    expect(selectPluginNewWorkspaceItems([plugin], "workspace")).toHaveLength(1)
    expect(selectPluginComposerPills([plugin], "session")).toHaveLength(1)
    expect(selectPluginInputActivities([plugin], "session")).toHaveLength(1)
    expect(selectPluginSessionActions([plugin], "session")).toHaveLength(1)
    expect(selectPluginWorkspaceRowBadges([plugin])).toHaveLength(1)
    expect(
      selectPluginSlashCommands([plugin], {
        folderId: 1,
        conversationId: 2,
        sessionKey: "s1",
      })
    ).toHaveLength(1)
    expect(selectPluginHeaderActions([plugin])).toHaveLength(1)
    expect(
      selectPluginCommands([plugin], { folderId: 1, conversationId: 2 })
    ).toHaveLength(1)
    expect(selectPluginAttachmentSources([plugin])).toHaveLength(1)
  })
})
