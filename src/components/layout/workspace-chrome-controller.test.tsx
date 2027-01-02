import {
  act,
  createEvent,
  fireEvent,
  render,
  waitFor,
} from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { ClosedWorkspaceTab } from "@/lib/closed-tab-stack"
import { DEFAULT_SHORTCUTS } from "@/lib/keyboard-shortcuts"
import {
  clearAskPanelFocusElement,
  setAskPanelFocusElement,
} from "@/lib/ask-panel-focus"
import {
  CLOSE_SHORTCUT_EVENT,
  type CloseShortcutPayload,
} from "@/lib/menu-close-shortcut"
import {
  resetDraftSourcesForTest,
  setDraftSource,
  useDraftSourcesStore,
} from "@/stores/draft-sources-store"

import { WorkspaceChromeController } from "./workspace-chrome-controller"

const state = vi.hoisted(() => ({
  mode: "fusion" as "conversation" | "fusion",
  activePane: "conversation" as "conversation" | "files",
  filesMaximized: false,
  conversationMaximized: false,
  activeTabId: "conv-1" as string | null,
  activeFileTabId: "browser:tab-1" as string | null,
  desktop: true,
  shortcuts: {} as Record<string, string>,
  listeners: new Map<string, (payload: unknown) => void>(),
  closed: null as ClosedWorkspaceTab | null,
  draftIsBlank: true,
}))

const spies = vi.hoisted(() => ({
  setAuxOpen: vi.fn(),
  closeTab: vi.fn(),
  closeFileTab: vi.fn(),
  switchTab: vi.fn(),
  switchFileTab: vi.fn(),
  closeAllFileTabs: vi.fn(),
  setActivePane: vi.fn(),
  closeCurrentWindow: vi.fn(() => Promise.resolve()),
  openNewConversationTab: vi.fn(() => ({ tabId: "draft-2" })),
  subscribe: vi.fn(),
}))

vi.mock("@/lib/api", () => ({ openSettingsWindow: vi.fn() }))
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: { id: 1, path: "/repo" } }),
}))
vi.mock("@/hooks/use-is-active-chat-mode", () => ({
  useIsActiveChatMode: () => false,
}))
vi.mock("@/contexts/sidebar-context", () => ({
  useSidebarContext: () => ({ toggle: vi.fn() }),
}))
vi.mock("@/contexts/aux-panel-context", () => ({
  useAuxPanelContext: () => ({ toggle: vi.fn(), setOpen: spies.setAuxOpen }),
  useOptionalAuxPanelContext: () => null,
  useOptionalAuxPanelTabs: () => null,
}))
vi.mock("@/contexts/terminal-context", () => ({
  useTerminalContext: () => ({ toggle: vi.fn() }),
}))
vi.mock("@/stores/tab-store", () => ({
  isBlankDraftTab: () => state.draftIsBlank,
  useVisibleConversationTabs: () =>
    state.activeTabId ? [{ id: state.activeTabId }] : [],
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({
    openNewConversationTab: spies.openNewConversationTab,
    openTab: vi.fn(),
    switchTab: spies.switchTab,
    closeTab: spies.closeTab,
  }),
  useTabStore: <T,>(
    selector: (s: { tabs: { id: string }[]; activeTabId: string | null }) => T
  ) =>
    selector({
      tabs: state.activeTabId ? [{ id: state.activeTabId }] : [],
      activeTabId: state.activeTabId,
    }),
}))
vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceView: () => ({
    mode: state.mode,
    activePane: state.activePane,
    filesMaximized: state.filesMaximized,
    conversationMaximized: state.conversationMaximized,
  }),
  useWorkspaceFileTabs: () => ({
    activeFileTabId: state.activeFileTabId,
    fileTabs: state.activeFileTabId ? [{ id: state.activeFileTabId }] : [],
  }),
  useWorkspaceActions: () => ({
    closeFileTab: spies.closeFileTab,
    closeAllFileTabs: spies.closeAllFileTabs,
    switchFileTab: spies.switchFileTab,
    openFilePreview: vi.fn(),
    openBrowserTab: vi.fn(),
    setActivePane: spies.setActivePane,
  }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: vi.fn() }),
}))
vi.mock("@/contexts/search-dialog-context", () => ({
  useSearchDialog: () => ({ open: false, setOpen: vi.fn() }),
}))
vi.mock("@/hooks/use-shortcut-settings", () => ({
  useShortcutSettings: () => ({ shortcuts: state.shortcuts }),
}))
vi.mock("@/stores/app-workspace-store", () => ({
  isConversationDeleted: () => false,
  useAppWorkspaceStore: { getState: () => ({ getFolder: () => null }) },
}))
vi.mock("@/lib/closed-tab-stack", () => ({
  popClosedTab: () => state.closed,
}))
vi.mock("@/components/conversations/search-command-dialog", () => ({
  SearchCommandDialog: () => null,
}))
vi.mock("@/components/layout/workspace-folder-dialog", () => ({
  WorkspaceFolderDialog: () => null,
}))
vi.mock("@/lib/transport", () => ({
  isDesktop: () => state.desktop,
  getShellTransport: () => ({ subscribe: spies.subscribe }),
}))
vi.mock("@/lib/platform", () => ({
  closeCurrentWindow: spies.closeCurrentWindow,
}))
vi.mock("@/lib/browser/window-label", () => ({
  getCurrentWindowLabel: () => "main",
}))

/** Render, and hand back the ⌘W the app menu would deliver. */
async function renderController(): Promise<
  (payload: CloseShortcutPayload) => void
> {
  render(<WorkspaceChromeController />)
  await waitFor(() =>
    expect(state.listeners.has(CLOSE_SHORTCUT_EVENT)).toBe(true)
  )
  return (payload) => {
    act(() => state.listeners.get(CLOSE_SHORTCUT_EVENT)?.(payload))
  }
}

function mount(html: string): void {
  document.body.insertAdjacentHTML("beforeend", html)
}

function focusIframe(id: string): void {
  const frame = document.getElementById(id)
  vi.spyOn(document, "hasFocus").mockReturnValue(true)
  vi.spyOn(document, "activeElement", "get").mockReturnValue(frame)
}

beforeEach(() => {
  state.mode = "fusion"
  state.activePane = "conversation"
  state.filesMaximized = false
  state.conversationMaximized = false
  state.activeTabId = "conv-1"
  state.activeFileTabId = "browser:tab-1"
  state.desktop = true
  state.shortcuts = { ...DEFAULT_SHORTCUTS }
  state.listeners.clear()
  spies.closeTab.mockClear()
  spies.closeFileTab.mockClear()
  spies.switchTab.mockClear()
  spies.switchFileTab.mockClear()
  spies.closeAllFileTabs.mockClear()
  spies.setActivePane.mockClear()
  spies.setAuxOpen.mockClear()
  spies.closeCurrentWindow.mockClear()
  spies.subscribe.mockReset()
  spies.subscribe.mockImplementation(
    async (event: string, handler: (payload: unknown) => void) => {
      state.listeners.set(event, handler)
      return () => state.listeners.delete(event)
    }
  )
})

afterEach(() => {
  clearAskPanelFocusElement()
  vi.restoreAllMocks()
  document.body.innerHTML = ""
})

describe("WorkspaceChromeController — ⌘W from the app menu", () => {
  it("closes the tab of the page that had focus, not the active pane's", async () => {
    mount(
      `<div data-workspace-pane="files"><div data-browser-surface="tab-1"></div></div>`
    )
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-1" })
    expect(spies.closeFileTab).toHaveBeenCalledWith("browser:tab-1")
    expect(spies.closeTab).not.toHaveBeenCalled()
    expect(spies.setActivePane).toHaveBeenCalledWith("files")
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  it("closes the conversation tab from an iframe in the transcript", async () => {
    state.activePane = "files"
    mount(
      `<div data-workspace-pane="conversation"><iframe id="frame"></iframe></div>`
    )
    focusIframe("frame")
    const press = await renderController()
    press({ window: "main", surfaceTabId: null })
    expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(spies.setActivePane).toHaveBeenCalledWith("conversation")
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  it("routes a page outside both panes the way the workspace routes ⌘W", async () => {
    state.activePane = "files"
    state.activeFileTabId = "file:%2Frepo%2Fa.html"
    // The side panel over a full-page route.
    mount(`<div><div data-browser-surface="tab-1"></div></div>`)
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-1" })
    expect(spies.closeFileTab).toHaveBeenCalledWith("file:%2Frepo%2Fa.html")
    expect(spies.setActivePane).not.toHaveBeenCalled()
  })

  it("routes ⌘W that no view held by the active pane", async () => {
    // The page that had the keyboard was just closed by the previous ⌘W.
    state.activePane = "files"
    vi.spyOn(document, "hasFocus").mockReturnValue(false)
    const press = await renderController()
    press({ window: "main", surfaceTabId: null })
    expect(spies.closeFileTab).toHaveBeenCalledWith("browser:tab-1")
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  // A press traced to a column the other one covers — reachable only where
  // the engine cannot report the hidden placeholder's visibility (no
  // `checkVisibility`, as here in jsdom) — must not move the pane into it,
  // and acts on the strip that is on screen.
  it("never moves the pane into a column a maximized conversation covers", async () => {
    state.conversationMaximized = true
    mount(
      `<div data-workspace-pane="files"><div data-browser-surface="tab-1"></div></div>`
    )
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-1" })
    expect(spies.setActivePane).not.toHaveBeenCalled()
    expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
    expect(spies.closeFileTab).not.toHaveBeenCalled()
  })

  // The file strip is hidden under the conversation: a pane last left on
  // "files" must not close a file tab nobody can see.
  it("routes ⌘W that no view held to a maximized conversation", async () => {
    state.activePane = "files"
    state.conversationMaximized = true
    vi.spyOn(document, "hasFocus").mockReturnValue(false)
    const press = await renderController()
    press({ window: "main", surfaceTabId: null })
    expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  it("still closes the window when the page heard ⌘W and let it through", async () => {
    mount(`<button id="button">x</button>`)
    vi.spyOn(document, "hasFocus").mockReturnValue(true)
    document.getElementById("button")?.focus()
    const press = await renderController()
    press({ window: "main", surfaceTabId: null })
    expect(spies.closeCurrentWindow).toHaveBeenCalledTimes(1)
    expect(spies.closeTab).not.toHaveBeenCalled()
    expect(spies.closeFileTab).not.toHaveBeenCalled()
  })

  it("closes the window when the pane it was pressed in has no tab", async () => {
    state.activeFileTabId = null
    mount(
      `<div data-workspace-pane="files"><div data-browser-surface="tab-1"></div></div>`
    )
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-1" })
    expect(spies.closeCurrentWindow).toHaveBeenCalledTimes(1)
    expect(spies.closeTab).not.toHaveBeenCalled()
  })

  it("keeps ⌘W on the window for someone who moved close-tab elsewhere", async () => {
    state.shortcuts = { ...DEFAULT_SHORTCUTS, close_current_tab: "mod+shift+x" }
    mount(
      `<div data-workspace-pane="files"><div data-browser-surface="tab-1"></div></div>`
    )
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-1" })
    expect(spies.closeCurrentWindow).toHaveBeenCalledTimes(1)
    expect(spies.closeFileTab).not.toHaveBeenCalled()
  })

  it("does nothing for a surface this window does not show", async () => {
    const press = await renderController()
    press({ window: "main", surfaceTabId: "tab-9" })
    expect(spies.closeTab).not.toHaveBeenCalled()
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  it("ignores ⌘W pressed in another workspace window", async () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(false)
    const press = await renderController()
    press({ window: "remote-workspace-2", surfaceTabId: null })
    expect(spies.closeTab).not.toHaveBeenCalled()
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  })

  it("listens only in the desktop app", () => {
    state.desktop = false
    render(<WorkspaceChromeController />)
    expect(spies.subscribe).not.toHaveBeenCalled()
  })
})

describe("WorkspaceChromeController — reopening a closed draft", () => {
  const picks = () => useDraftSourcesStore.getState().picks
  const reopen = (source?: string) => {
    state.closed = {
      kind: "conversation",
      key: "draft-1",
      index: 1,
      folderId: 1,
      conversationId: null,
      agentType: "codex",
      ...(source ? { source } : {}),
      title: "",
      workingDir: "/repo",
      isPinned: true,
    }
    render(<WorkspaceChromeController />)
    fireEvent.keyDown(document, { key: "t", metaKey: true, shiftKey: true })
  }
  beforeEach(() => {
    resetDraftSourcesForTest()
    spies.openNewConversationTab.mockClear()
  })
  afterEach(() => {
    state.closed = null
    state.draftIsBlank = true
  })

  it("brings its agent and the source picked for it back", () => {
    reopen("codex@work")
    expect(spies.openNewConversationTab).toHaveBeenCalledWith(1, "/repo", {
      index: 1,
      forceAgent: "codex",
    })
    expect(picks()).toEqual({ "draft-2": "codex@work" })
  })

  it("leaves one that had no pick to the rules", () => {
    // The group's own draft, which it is reopened in.
    setDraftSource("draft-2", "codex@home")
    reopen()
    expect(picks()).toEqual({})
  })

  it("leaves a draft with something in it on the source picked there", () => {
    state.draftIsBlank = false
    setDraftSource("draft-2", "codex@home")
    reopen("codex@work")
    expect(picks()).toEqual({ "draft-2": "codex@home" })
  })
})

describe("WorkspaceChromeController — ⌘W the page hears", () => {
  it("closes the active pane's tab and keeps the keystroke from the menu", () => {
    render(<WorkspaceChromeController />)
    const event = createEvent.keyDown(document, { key: "w", metaKey: true })
    fireEvent(document, event)
    expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
    expect(event.defaultPrevented).toBe(true)
  })

  it("closes the conversation tab while the conversation is maximized, whatever the pane", () => {
    state.activePane = "files"
    state.conversationMaximized = true
    render(<WorkspaceChromeController />)
    const event = createEvent.keyDown(document, { key: "w", metaKey: true })
    fireEvent(document, event)
    expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(event.defaultPrevented).toBe(true)
  })

  // The rest of the strip shortcuts follow the same rule: the numbered jump
  // picks from the conversation strip, and "close all file tabs" declines —
  // with the file strip hidden, it would empty a column nobody can see.
  it("keeps the other tab shortcuts off the hidden file strip while the conversation is maximized", () => {
    state.activePane = "files"
    state.conversationMaximized = true
    render(<WorkspaceChromeController />)

    const jump = createEvent.keyDown(document, {
      key: "1",
      code: "Digit1",
      metaKey: true,
    })
    fireEvent(document, jump)
    expect(spies.switchTab).toHaveBeenCalledWith("conv-1")
    expect(spies.switchFileTab).not.toHaveBeenCalled()
    expect(jump.defaultPrevented).toBe(true)

    const closeAll = createEvent.keyDown(document, {
      key: "w",
      metaKey: true,
      shiftKey: true,
    })
    fireEvent(document, closeAll)
    expect(spies.closeAllFileTabs).not.toHaveBeenCalled()
    expect(closeAll.defaultPrevented).toBe(false)
  })

  it("lets it through when the active pane has nothing to close", () => {
    state.activePane = "files"
    state.activeFileTabId = null
    render(<WorkspaceChromeController />)
    const event = createEvent.keyDown(document, { key: "w", metaKey: true })
    fireEvent(document, event)
    expect(spies.closeFileTab).not.toHaveBeenCalled()
    expect(event.defaultPrevented).toBe(false)
  })
})

it("collapses the auxiliary ask editor on keyboard and native menu close without closing a main tab", async () => {
  mount(
    '<aside data-aux-panel><div data-ask-panel><input id="ask-input" /></div></aside>'
  )
  const press = await renderController()
  const input = document.getElementById("ask-input")!
  input.focus()
  fireEvent.keyDown(input, { key: "w", code: "KeyW", metaKey: true })
  expect(spies.setAuxOpen).toHaveBeenCalledWith(false)
  expect(spies.closeTab).not.toHaveBeenCalled()
  vi.spyOn(document, "hasFocus").mockReturnValue(true)
  press({ window: "main", surfaceTabId: null })
  expect(spies.setAuxOpen).toHaveBeenCalledTimes(2)
  expect(spies.closeCurrentWindow).not.toHaveBeenCalled()
  expect(spies.closeTab).not.toHaveBeenCalled()
})

it("routes close from a portalled ask control until it loses focus", async () => {
  mount('<input id="menu" />')
  await renderController()
  const menu = document.getElementById("menu")!
  menu.focus()
  setAskPanelFocusElement(menu)
  fireEvent.keyDown(menu, { key: "w", code: "KeyW", metaKey: true })
  expect(spies.setAuxOpen).toHaveBeenCalledWith(false)
  expect(spies.closeTab).not.toHaveBeenCalled()
  clearAskPanelFocusElement(menu)
  fireEvent.keyDown(menu, { key: "w", code: "KeyW", metaKey: true })
  expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
})

it("keeps Cmd-W closing the active workspace tab when focus is inside non-ask aux tabs", async () => {
  mount(
    '<aside data-aux-panel><div data-testid="file-tree"><input id="file-input" /></div></aside>'
  )
  await renderController()
  const input = document.getElementById("file-input")!
  input.focus()
  fireEvent.keyDown(input, { key: "w", code: "KeyW", metaKey: true })
  expect(spies.closeTab).toHaveBeenCalledWith("conv-1")
  expect(spies.setAuxOpen).not.toHaveBeenCalled()
})
