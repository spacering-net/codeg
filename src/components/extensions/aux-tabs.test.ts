import { renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { createElement, type ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

// The aux panel's tab bodies are whole subsystems; only the panel's own
// rules are under test here.
vi.mock("@/components/layout/aux-panel-session-details-tab", () => ({
  SessionDetailsTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-file-tree-tab", () => ({
  FileTreeTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-git-changes-tab", () => ({
  GitChangesTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-git-log-tab", () => ({
  GitLogTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-automations-tab", () => ({
  AutomationsAuxTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-tasks-tab", () => ({
  TasksAuxTab: () => null,
}))
vi.mock("@/components/layout/aux-panel-forge-tab", () => ({
  ForgeAuxTab: () => null,
}))
vi.mock("@/components/extensions/panel-host", () => ({
  ExtensionPanelHost: () => null,
}))

import { resolveAuxTabView } from "@/components/layout/aux-panel"
import {
  AUX_PANEL_TABS,
  getAuxTabOrder,
  mergeAuxTabOrder,
  moveAuxTab,
  resetAuxTabOrderCacheForTests,
  saveAuxTabOrder,
  visibleAuxTabOrder,
  type AuxTabKey,
} from "@/lib/aux-panel-tab-order"
import type {
  ExtensionContributions,
  PanelContribution,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { useExtensionAuxTabs } from "./aux-tabs"

const ORDER_KEY = "workspace:right-sidebar-tab-order"
const BOARD = "ext:acme.jira:board"
const NOTES = "ext:acme.alpha:notes"

function panel(
  instance: string,
  id: string,
  over: Partial<PanelContribution> = {}
): PanelView {
  return {
    key: `ext:${instance}:${id}`,
    panel: {
      id,
      title: { en: `${id} title`, "zh-CN": `${id} 标题` },
      placements: ["workspace", "page"],
      ui: "declarative",
      ...over,
    },
  }
}

function extension(
  instance: string,
  panels: PanelView[],
  activation = `${instance}-1`
): ExtensionContributions {
  return {
    instance,
    activation,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: instance },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels,
    statusBar: [],
    navBadges: [],
  }
}

const jira = extension("acme.jira", [
  panel("acme.jira", "board", { icon: "kanban" }),
  panel("acme.jira", "issue", { placements: ["workspace"] }),
  panel("acme.jira", "report", { placements: ["page"] }),
])
const alpha = extension("acme.alpha", [panel("acme.alpha", "notes")])

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function wrapper({ children }: { children: ReactNode }) {
  // The provider's props require `children` (a .ts file has no JSX).
  // eslint-disable-next-line react/no-children-prop
  return createElement(NextIntlClientProvider, {
    locale: "en",
    messages: {},
    children,
  })
}

beforeEach(() => {
  localStorage.clear()
  resetAuxTabOrderCacheForTests()
})

afterEach(() => {
  resetExtensionsStore()
})

describe("useExtensionAuxTabs", () => {
  it("lists workspace-placed panels as ext:<instance>:<panel> tabs", () => {
    show([jira, alpha])
    const { result } = renderHook(() => useExtensionAuxTabs(), { wrapper })
    // By instance id, then as declared; a page-only panel is not a tab.
    expect(result.current.map((tab) => tab.key)).toEqual([
      NOTES,
      BOARD,
      "ext:acme.jira:issue",
    ])
    expect(result.current[1]).toMatchObject({
      instance: "acme.jira",
      label: "board title",
      icon: "kanban",
      extension: jira,
    })
    expect(result.current[2].icon).toBeNull()

    // Switched off: no tabs, whatever the store still holds.
    show([jira, alpha], false)
    const off = renderHook(() => useExtensionAuxTabs(), { wrapper })
    expect(off.result.current).toEqual([])
  })

  it("keeps an absent extension tab's place in the stored order", () => {
    const stored: AuxTabKey[] = [
      "session_details",
      "file_tree",
      BOARD,
      "changes",
      "git_log",
      "automations",
      "tasks",
      "project_knowledge",
      "project_todo",
      "issues",
      "pull_requests",
    ]
    saveAuxTabOrder(stored)
    resetAuxTabOrderCacheForTests()
    // Read back from storage with the extension away: kept, not shown.
    expect(getAuxTabOrder()).toEqual(stored)
    const away = visibleAuxTabOrder(getAuxTabOrder(), [])
    expect(away).toEqual(AUX_PANEL_TABS)

    // Reordering what shows while it is away keeps its slot.
    const moved = moveAuxTab(away, "changes", -1)
    saveAuxTabOrder(mergeAuxTabOrder(getAuxTabOrder(), moved))
    expect(getAuxTabOrder()).toEqual([
      "session_details",
      "changes",
      BOARD,
      "file_tree",
      "git_log",
      "automations",
      "tasks",
      "project_knowledge",
      "project_todo",
      "issues",
      "pull_requests",
    ])
    expect(JSON.parse(localStorage.getItem(ORDER_KEY) ?? "[]")).toContain(BOARD)

    // Back: shown where it was; a newly contributed tab goes last.
    expect(visibleAuxTabOrder(getAuxTabOrder(), [NOTES, BOARD])).toEqual([
      "session_details",
      "changes",
      BOARD,
      "file_tree",
      "git_log",
      "automations",
      "tasks",
      "project_knowledge",
      "project_todo",
      "issues",
      "pull_requests",
      NOTES,
    ])
  })

  it("falls back to a built-in tab when the active extension tab disappears", () => {
    const present = new Set([BOARD])
    expect(resolveAuxTabView(BOARD, 1, false, present)).toEqual({
      showFolderTabs: true,
      showChatTabs: false,
      filesDisabled: false,
      effectiveTab: BOARD,
    })
    // Its extension went away (disabled, reloading, uninstalled).
    expect(resolveAuxTabView(BOARD, 1, false, new Set())).toEqual({
      showFolderTabs: true,
      showChatTabs: false,
      filesDisabled: false,
      effectiveTab: "session_details",
    })
    // Built-in tabs are not affected by which extensions are present.
    expect(resolveAuxTabView("tasks", 1, false, new Set()).effectiveTab).toBe(
      "tasks"
    )
  })

  it("follows the same visibility rule as the built-in non-file tabs", () => {
    const present = new Set([BOARD])
    for (const [folderId, chatMode] of [
      [null, false],
      [1, true],
    ] as const) {
      const builtIn = resolveAuxTabView("issues", folderId, chatMode, present)
      const own = resolveAuxTabView(BOARD, folderId, chatMode, present)
      expect(own).toEqual(builtIn)
      expect(own).toMatchObject({
        showFolderTabs: false,
        effectiveTab: "session_details",
      })
    }
    expect(resolveAuxTabView(BOARD, 1, false, present).showFolderTabs).toBe(
      resolveAuxTabView("issues", 1, false, present).showFolderTabs
    )
  })

  it("keeps the tab order across a reconnect's snapshot refetch", () => {
    show([jira])
    const before = renderHook(() => useExtensionAuxTabs(), { wrapper })
    const shown = visibleAuxTabOrder(
      getAuxTabOrder(),
      before.result.current.map((tab) => tab.key)
    )
    // The user drags the board to the top.
    saveAuxTabOrder(
      mergeAuxTabOrder(
        getAuxTabOrder(),
        moveAuxTab(shown, BOARD, -shown.indexOf(BOARD))
      )
    )
    const stored = getAuxTabOrder()
    expect(stored[0]).toBe(BOARD)

    // Reconnect: the store is emptied and a new snapshot (a new activation)
    // comes in. The preference is untouched throughout.
    resetExtensionsStore()
    expect(getAuxTabOrder()).toBe(stored)
    show([extension("acme.jira", jira.panels, "acme.jira-2")])
    const after = renderHook(() => useExtensionAuxTabs(), { wrapper })
    expect(
      visibleAuxTabOrder(
        getAuxTabOrder(),
        after.result.current.map((tab) => tab.key)
      )[0]
    ).toBe(BOARD)
    expect(localStorage.getItem(ORDER_KEY)).toContain(BOARD)
  })
})
