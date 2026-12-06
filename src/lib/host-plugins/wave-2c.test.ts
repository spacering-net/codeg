import { describe, expect, it, vi } from "vitest"
import {
  buildPluginSlashCommandInput,
  executePluginUiAction,
  formatPluginCommandResult,
  formatPluginHeaderActionResult,
  matchPluginSlashCommandText,
  matchesPluginCommandQuery,
  parsePluginAttachmentSearchOutput,
  parsePluginSlashCommandOutput,
  selectPluginAttachmentSources,
  selectPluginCommands,
  selectPluginComposerPills,
  selectPluginHeaderActions,
  selectPluginInputActivities,
  selectPluginSessionActions,
  selectPluginSlashCommands,
  validateComposerActionResult,
  validateInputActivityResult,
  type InstalledPlugin,
  type PluginUiAction,
} from "./index"

function basePlugin(
  overrides: Partial<InstalledPlugin["manifest"]> & {
    enabled?: boolean
  } = {}
): InstalledPlugin {
  const { enabled = true, ...manifestOverrides } = overrides
  return {
    enabled,
    manifest: {
      id: "codeg.wave2c",
      name: "Wave 2C Demo",
      version: "1.0.0",
      client: { entry: "client.html" },
      server: {
        entry: "server.mjs",
        methods: ["run", "search", "activity", "slash"],
      },
      contributes: {
        workspacePanels: [
          { id: "notes", title: "Notes", view: "text", text: "Hello" },
        ],
        screens: [{ id: "guide", title: "Guide" }],
        clientSurfaces: [
          { id: "picker", title: "Picker", slot: "composer" },
          { id: "header", title: "Header", slot: "sessionHeader" },
        ],
        commands: [],
        hooks: [],
      },
      ...manifestOverrides,
    },
  }
}

describe("executePluginUiAction (P1-1 unified type dispatcher)", () => {
  it("dispatches all 5 type-tagged PluginUiAction variants and returns false when handler is absent", async () => {
    const openWorkspacePanel = vi.fn()
    const openScreen = vi.fn()
    const callMethod = vi.fn().mockResolvedValue({ ok: true })
    const insertText = vi.fn()
    const openClientSurface = vi.fn()

    const handlers = {
      pluginId: "codeg.demo",
      openWorkspacePanel,
      openScreen,
      callMethod,
      insertText,
      openClientSurface,
    }

    const actions: PluginUiAction[] = [
      { type: "openWorkspacePanel", panelId: "notes" },
      { type: "openScreen", screenId: "guide" },
      { type: "callMethod", method: "run", input: { folderId: 1 } },
      { type: "insertText", text: "hello" },
      { type: "openClientSurface", surfaceId: "picker" },
    ]

    for (const action of actions) {
      expect(await executePluginUiAction(action, handlers)).toBe(true)
    }

    expect(openWorkspacePanel).toHaveBeenCalledWith("codeg.demo:notes")
    expect(openScreen).toHaveBeenCalledWith("codeg.demo:guide")
    expect(callMethod).toHaveBeenCalledWith("codeg.demo", "run", {
      folderId: 1,
    })
    expect(insertText).toHaveBeenCalledWith("hello")
    expect(openClientSurface).toHaveBeenCalledWith("codeg.demo:picker")

    expect(
      await executePluginUiAction(
        { type: "insertText", text: "nope" },
        { pluginId: "codeg.demo" }
      )
    ).toBe(false)
  })
})

describe("scoped-commands (#1273) including keywordsTranslations", () => {
  it("resolves keywordsTranslations by exact locale, canonical tag, base language, and falls back to keywords", () => {
    const plugin = basePlugin({
      contributes: {
        workspacePanels: [
          { id: "notes", title: "Notes", view: "text", text: "Hello" },
        ],
        screens: [{ id: "guide", title: "Guide" }],
        commands: [
          {
            id: "open-guide",
            title: "Open Guide",
            titleTranslations: { "zh-CN": "打开指南", es: "Abrir guía" },
            description: "Help docs",
            keywords: ["help", "guide"],
            keywordsTranslations: {
              "zh-CN": ["指南", "帮助", "指南", "   ", "bad\nkw"],
              es: ["ayuda", "guía"],
            },
            scope: "global",
            action: { type: "openScreen", screenId: "guide" },
          },
          {
            id: "legacy-kind-cmd",
            title: "Legacy Kind",
            scope: "global",
            action: {
              kind: "openScreen",
              screenId: "guide",
            } as unknown as { type: "openScreen"; screenId: string },
          },
        ],
        hooks: [],
      },
    })

    const zh = selectPluginCommands(
      [plugin],
      { folderId: null, conversationId: null },
      "zh-CN"
    )
    expect(zh).toHaveLength(1)
    expect(zh[0].keywords).toEqual(["指南", "帮助"])
    expect(matchesPluginCommandQuery(zh[0], "帮助")).toBe(true)

    // Canonicalization (`zh_cn` -> `zh-CN`)
    const zhCanonical = selectPluginCommands(
      [plugin],
      { folderId: null, conversationId: null },
      "zh_cn"
    )
    expect(zhCanonical[0].keywords).toEqual(["指南", "帮助"])

    // Base language fallback (`es-MX` -> `es`)
    const esMx = selectPluginCommands(
      [plugin],
      { folderId: null, conversationId: null },
      "es-MX"
    )
    expect(esMx[0].keywords).toEqual(["ayuda", "guía"])
    expect(matchesPluginCommandQuery(esMx[0], "ayuda")).toBe(true)

    // Default fallback when locale not in keywordsTranslations
    const en = selectPluginCommands(
      [plugin],
      { folderId: null, conversationId: null },
      "en"
    )
    expect(en[0].keywords).toEqual(["help", "guide"])
    expect(formatPluginCommandResult({ summary: "  ok  " })).toBe("ok")
  })
})

describe("header-actions (#1272)", () => {
  it("selects valid type-tagged actions and rejects legacy kind actions", () => {
    const plugin = basePlugin({
      contributes: {
        workspacePanels: [
          { id: "notes", title: "Notes", view: "text", text: "Hello" },
        ],
        screens: [{ id: "guide", title: "Guide" }],
        commands: [],
        hooks: [],
        headerActions: [
          {
            id: "valid",
            title: "Run Check",
            label: "Check",
            action: { type: "callMethod", method: "run" },
          },
          {
            id: "legacy-kind",
            title: "Legacy",
            action: { kind: "callMethod", method: "run" } as unknown as {
              type: "callMethod"
              method: string
            },
          },
        ],
      },
    })

    const actions = selectPluginHeaderActions([plugin], "en")
    expect(actions).toHaveLength(1)
    expect(actions[0].id).toBe("valid")
    expect(formatPluginHeaderActionResult({ message: "Ready" })).toBe("Ready")
  })
})

describe("slash-commands (#1267)", () => {
  it("filters by scope/reserved names, builds inputs, and validates output", () => {
    const plugin = basePlugin({
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        slashCommands: [
          {
            name: "ws-check",
            description: "Check workspace",
            scope: "workspace",
            method: "slash",
          },
          {
            name: "sess-check",
            description: "Check session",
            scope: "session",
            method: "slash",
          },
        ],
      },
    })

    const draftCtx = { folderId: 5, conversationId: null, sessionKey: "tab-1" }
    const commands = selectPluginSlashCommands(
      [plugin],
      draftCtx,
      "en",
      new Set(["reserved"])
    )
    expect(commands.map((c) => c.name)).toEqual(["ws-check"])

    const matched = matchPluginSlashCommandText("/ws-check arg1", commands)
    expect(matched?.args).toBe("arg1")
    expect(buildPluginSlashCommandInput(commands[0], "arg1", draftCtx)).toEqual(
      {
        ok: true,
        input: {
          name: "ws-check",
          args: "arg1",
          folderId: 5,
          conversationId: null,
        },
      }
    )

    expect(parsePluginSlashCommandOutput(null)).toEqual({
      ok: true,
      message: null,
    })
    expect(parsePluginSlashCommandOutput({ message: "Done" })).toEqual({
      ok: true,
      message: "Done",
    })
    expect(parsePluginSlashCommandOutput({ message: "bad\u202E" })).toEqual({
      ok: false,
    })
  })
})

describe("attachment-sources (#1274)", () => {
  it("selects valid sources and filters unsafe URLs or oversized text", () => {
    const plugin = basePlugin({
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        attachmentSources: [
          {
            id: "issues",
            title: "Attach Issue",
            pickerTitle: "Pick Issue",
            searchPlaceholder: "Search...",
            method: "search",
          },
        ],
      },
    })

    const sources = selectPluginAttachmentSources([plugin], "en")
    expect(sources).toHaveLength(1)

    const items = parsePluginAttachmentSearchOutput({
      items: [
        {
          id: "1",
          identifier: "ISS-1",
          title: "Valid issue",
          url: "https://example.com/1",
          text: "Issue body",
        },
        {
          id: "2",
          title: "Bad URL",
          url: "javascript:alert(1)",
          text: "nope",
        },
      ],
    })
    expect(items).toHaveLength(1)
    expect(items[0].id).toBe("1")
  })
})

describe("composer-pills, session-actions & input-activities (#1280)", () => {
  it("accepts type-tagged actions and strictly rejects legacy kind on pills, menus, and session actions", () => {
    const plugin = basePlugin({
      contributes: {
        workspacePanels: [
          { id: "notes", title: "Notes", view: "text", text: "Hello" },
        ],
        screens: [{ id: "guide", title: "Guide" }],
        clientSurfaces: [{ id: "picker", title: "Picker", slot: "composer" }],
        commands: [],
        hooks: [],
        composerPills: [
          {
            id: "valid-menu",
            title: "Templates",
            action: {
              type: "menu",
              items: [
                {
                  id: "one",
                  title: "Insert One",
                  action: {
                    type: "insertText",
                    text: "Hello",
                    textTranslations: { "zh-CN": "你好" },
                  },
                },
              ],
            },
          },
          {
            id: "legacy-kind-menu",
            title: "Bad Menu",
            action: {
              kind: "menu",
              items: [
                {
                  id: "one",
                  title: "One",
                  action: { kind: "insertText", text: "x" },
                },
              ],
            } as unknown as { type: "insertText"; text: string },
          },
          {
            id: "legacy-kind-leaf",
            title: "Bad Leaf",
            action: {
              kind: "openScreen",
              screenId: "guide",
            } as unknown as { type: "openScreen"; screenId: string },
          },
        ],
        sessionActions: [
          {
            id: "valid-sa",
            title: "Open Picker",
            action: { type: "openClientSurface", surfaceId: "picker" },
          },
          {
            id: "legacy-kind-sa",
            title: "Bad Session Action",
            action: {
              kind: "callMethod",
              method: "run",
            } as unknown as { type: "callMethod"; method: string },
          },
        ],
        inputActivities: [
          {
            id: "status",
            title: "Status",
            method: "activity",
          },
        ],
      },
    })

    const pills = selectPluginComposerPills([plugin], "session", "zh-CN")
    expect(pills).toHaveLength(1)
    expect(pills[0].id).toBe("valid-menu")
    expect(pills[0].action).toEqual({
      type: "menu",
      items: [
        {
          id: "one",
          title: "Insert One",
          action: { type: "insertText", text: "你好" },
        },
      ],
    })

    const sessionActions = selectPluginSessionActions([plugin], "session", "en")
    expect(sessionActions).toHaveLength(1)
    expect(sessionActions[0].id).toBe("valid-sa")

    const activities = selectPluginInputActivities([plugin], "draft", "en")
    expect(activities).toHaveLength(1)

    expect(
      validateComposerActionResult({ insertText: "hi\r\n", notice: " ok " })
    ).toEqual({ insertText: "hi\n", notice: "ok" })
    expect(
      validateInputActivityResult({
        visible: true,
        tone: "warning",
        title: "Heads up",
        detail: "Details",
      })
    ).toEqual({
      visible: true,
      tone: "warning",
      title: "Heads up",
      detail: "Details",
    })
  })
})
