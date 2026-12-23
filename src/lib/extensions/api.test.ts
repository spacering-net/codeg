import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import * as api from "./api"
import { createMockTransport, type MockTransport } from "./mock-transport"
import type { SettingsTarget, SourceSpec } from "./types.gen"

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
})

const target: SettingsTarget = { kind: "installed", record: 3 }
const source: SourceSpec = {
  kind: "npm",
  package: "@acme/board",
  selector: { kind: "tag", tag: "latest" },
}

/** Every exported command function, how the test calls it, and the
 *  command name and arguments the backend must see
 *  (`contract-draft/commands.md`). */
const CASES: Array<{
  run: () => Promise<unknown>
  command: string
  args: Record<string, unknown>
}> = [
  {
    run: () => api.getExperimentalSettings(),
    command: "get_experimental_settings",
    args: {},
  },
  {
    run: () => api.setExperimentalFeature("extensions", true),
    command: "set_experimental_feature",
    args: { feature: "extensions", enabled: true },
  },
  {
    run: () => api.getContributions(),
    command: "extensions_contributions",
    args: {},
  },
  {
    run: () => api.getContributionDeltas("g1", 41),
    command: "extensions_contribution_deltas",
    args: { generation: "g1", after: 41 },
  },
  {
    run: () =>
      api.panelRequest({ key: "ext:acme.jira:issue", name: "refresh" }),
    command: "extensions_panel_request",
    args: {
      key: "ext:acme.jira:issue",
      name: "refresh",
      input: null,
      context: null,
    },
  },
  {
    run: () =>
      api.invokeCommand({
        instance: "acme.jira",
        command: "sync",
        args: { all: true },
      }),
    command: "extensions_command_invoke",
    args: { instance: "acme.jira", command: "sync", args: { all: true } },
  },
  {
    run: () => api.openFrame("ext:acme.jira:board"),
    command: "extensions_frame_open",
    args: { key: "ext:acme.jira:board" },
  },
  {
    run: () => api.frameResourceBase(3),
    command: "extensions_frame_resource_base",
    args: { connectionId: 3 },
  },
  {
    run: () =>
      api.callFrame({
        frameId: "f1",
        method: "frame/request",
        params: { name: "load" },
        context: { folderId: "3" },
      }),
    command: "extensions_frame_call",
    args: {
      frameId: "f1",
      method: "frame/request",
      params: { name: "load" },
      context: { folderId: "3" },
    },
  },
  {
    run: () => api.closeFrame("f1"),
    command: "extensions_frame_close",
    args: { frameId: "f1" },
  },
  { run: () => api.listExtensions(), command: "extensions_list", args: {} },
  {
    run: () => api.getExtension("dev:acme.jira"),
    command: "extensions_get",
    args: { instance: "dev:acme.jira" },
  },
  {
    run: () => api.parseSource("@acme/board"),
    command: "extensions_parse_source",
    args: { input: "@acme/board" },
  },
  {
    run: () => api.previewInstall(source),
    command: "extensions_preview_install",
    args: { source },
  },
  {
    run: () => api.previewUpdate("acme.jira"),
    command: "extensions_preview_update",
    args: { id: "acme.jira" },
  },
  {
    run: () => api.confirmInstall("p1", "a".repeat(64)),
    command: "extensions_confirm_install",
    args: { previewId: "p1", consent: "a".repeat(64) },
  },
  {
    run: () => api.discardPreview("p1"),
    command: "extensions_discard_preview",
    args: { previewId: "p1" },
  },
  {
    run: () => api.setExtensionEnabled("acme.jira", false),
    command: "extensions_set_enabled",
    args: { id: "acme.jira", enabled: false },
  },
  {
    run: () => api.uninstallExtension("acme.jira"),
    command: "extensions_uninstall",
    args: { id: "acme.jira" },
  },
  {
    run: () => api.restartExtension("acme.jira"),
    command: "extensions_restart",
    args: { instance: "acme.jira" },
  },
  {
    run: () => api.checkExtensionUpdates(),
    command: "extensions_check_updates",
    args: { id: null },
  },
  {
    run: () => api.getExtensionLogs("acme.jira", 0),
    command: "extensions_logs",
    args: { instance: "acme.jira", after: 0, waitMs: null },
  },
  {
    run: () => api.getExtensionSettings("acme.jira"),
    command: "extensions_settings_get",
    args: { instance: "acme.jira" },
  },
  {
    run: () => api.saveExtensionSettings("acme.jira", target, { team: "a" }),
    command: "extensions_settings_save",
    args: { instance: "acme.jira", target, values: { team: "a" } },
  },
  {
    run: () => api.resetExtensionSettings("acme.jira", target),
    command: "extensions_settings_reset",
    args: { instance: "acme.jira", target },
  },
  {
    run: () =>
      api.setExtensionSettingSecret("acme.jira", target, "token", null),
    command: "extensions_settings_set_secret",
    args: { instance: "acme.jira", target, key: "token", value: null },
  },
  {
    run: () => api.setAutoAnswerPermissions("acme.guard", false),
    command: "extensions_set_auto_answer_permissions",
    args: { instance: "acme.guard", enabled: false },
  },
  {
    run: () => api.setKeepPagesAlive("acme.jira", true),
    command: "extensions_set_keep_pages_alive",
    args: { instance: "acme.jira", enabled: true },
  },
  {
    run: () => api.getOpenUrlOrigins("acme.jira"),
    command: "extensions_open_url_origins",
    args: { instance: "acme.jira" },
  },
  {
    run: () =>
      api.setOpenUrlOrigin("acme.jira", "https://acme.atlassian.net", true),
    command: "extensions_set_open_url_origin",
    args: {
      instance: "acme.jira",
      origin: "https://acme.atlassian.net",
      allowed: true,
    },
  },
  {
    run: () => api.getExtensionSources(),
    command: "extensions_sources_get",
    args: {},
  },
  {
    run: () => api.addExtensionIndex("https://ext.example.com/index.json"),
    command: "extensions_index_add",
    args: { url: "https://ext.example.com/index.json" },
  },
  {
    run: () => api.removeExtensionIndex("https://ext.example.com/index.json"),
    command: "extensions_index_remove",
    args: { url: "https://ext.example.com/index.json" },
  },
  {
    run: () => api.refreshExtensionIndexes(),
    command: "extensions_index_refresh",
    args: { url: null },
  },
  {
    run: () =>
      api.getExtensionIndexEntries("https://ext.example.com/index.json"),
    command: "extensions_index_entries",
    args: { url: "https://ext.example.com/index.json" },
  },
  {
    run: () => api.setNpmRegistry(null),
    command: "extensions_npm_set_registry",
    args: { url: null },
  },
  {
    run: () => api.setNpmToken("t0k"),
    command: "extensions_npm_set_token",
    args: { token: "t0k" },
  },
  {
    run: () => api.linkDevFolder("/home/me/board"),
    command: "extensions_dev_link",
    args: { path: "/home/me/board", consent: null },
  },
  {
    run: () => api.unlinkDevFolder("acme.board"),
    command: "extensions_dev_unlink",
    args: { id: "acme.board" },
  },
  // Phase two.
  {
    run: () =>
      api.contribRequest({
        instance: "acme.board",
        kind: "slashCommand",
        id: "issue",
      }),
    command: "extensions_contrib_request",
    args: {
      instance: "acme.board",
      kind: "slashCommand",
      id: "issue",
      input: null,
    },
  },
  {
    run: () => api.listTimelineItems("12"),
    command: "extensions_timeline_items",
    args: { conversationId: "12" },
  },
]

describe("extension commands", () => {
  it("covers all 39 extension commands and the 2 switch commands", () => {
    // 33 of phase one, FR2's resource base (CCR FR2-1), the 2 of phase
    // two, the 2 of `ui/openUrl`'s allowed sites, the one keeping pages
    // alive, and the 2 switch commands.
    expect(new Set(CASES.map((c) => c.command)).size).toBe(41)
  })

  for (const { run, command, args } of CASES) {
    it(`calls ${command} with its arguments`, async () => {
      backend.answer(command, null)
      await run()
      expect(backend.callsTo(command).map((call) => call.args)).toEqual([args])
    })
  }

  it("answers what the backend answered", async () => {
    backend.answer("extensions_list", [{ instance: "acme.jira" }])
    await expect(api.listExtensions()).resolves.toEqual([
      { instance: "acme.jira" },
    ])
  })

  it("gives slow commands a longer transport timeout", async () => {
    backend.answer("extensions_preview_install", null)
    backend.answer("extensions_panel_request", null)
    await api.previewInstall(source)
    await api.panelRequest({ key: "ext:acme.jira:issue", name: "x" })
    expect(
      backend.lastCall("extensions_preview_install")?.options?.timeoutMs
    ).toBeGreaterThan(60_000)
    expect(
      backend.lastCall("extensions_panel_request")?.options?.timeoutMs
    ).toBeGreaterThan(30_000)
  })

  it("clamps a log wait and waits longer than it on the transport", async () => {
    backend.answer("extensions_logs", null)
    await api.getExtensionLogs("acme.jira", 7, 60_000)
    const call = backend.lastCall("extensions_logs")
    expect(call?.args).toEqual({
      instance: "acme.jira",
      after: 7,
      waitMs: api.MAX_LOG_WAIT_MS,
    })
    expect(call?.options?.timeoutMs).toBeGreaterThan(api.MAX_LOG_WAIT_MS)
  })

  it("hands a log read's cancel signal to the transport", async () => {
    backend.answer("extensions_logs", null)
    const controller = new AbortController()
    await api.getExtensionLogs("acme.jira", 7, 1_000, controller.signal)
    expect(backend.lastCall("extensions_logs")?.options?.signal).toBe(
      controller.signal
    )
  })

  it("passes a rejection through unchanged", async () => {
    const error = { code: "not_found", message: "no such extension" }
    backend.fail("extensions_get", error)
    await expect(api.getExtension("acme.nope")).rejects.toBe(error)
  })
})

describe("extension events", () => {
  it("subscribes each event under its frozen name", async () => {
    const seen: string[] = []
    const offs = await Promise.all([
      api.onContributionsChanged(() => seen.push("changed")),
      api.onContributionDelta(() => seen.push("delta")),
      api.onOpenPanel(() => seen.push("open-panel")),
      api.onExtensionNotification(() => seen.push("notify")),
      api.onInstallsChanged(() => seen.push("installs-changed")),
      api.onExperimentalSettingsChanged(() => seen.push("experimental")),
    ])
    for (const event of [
      "extensions://changed",
      "extensions://delta",
      "extensions://open-panel",
      "extensions://notify",
      "extensions://installs-changed",
      "experimental-settings://changed",
    ]) {
      backend.emit(event, {})
    }
    expect(seen).toEqual([
      "changed",
      "delta",
      "open-panel",
      "notify",
      "installs-changed",
      "experimental",
    ])
    for (const off of offs) off()
    backend.emit("extensions://changed", {})
    expect(seen).toHaveLength(6)
  })
})
