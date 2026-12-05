import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { TabItem } from "@/contexts/tab-context"
import type { FileWorkspaceTab } from "@/contexts/workspace-context"

const mocks = vi.hoisted(() => ({
  mode: "fusion" as "fusion" | "conversation",
  activePane: "conversation" as "conversation" | "files",
  isConversations: true,
  conversationTabs: [] as TabItem[],
  activeTabId: null as string | null,
  fileTabs: [] as FileWorkspaceTab[],
  activeFileTabId: null as string | null,
  switchTab: vi.fn(),
  closeTab: vi.fn(),
  switchFileTab: vi.fn(),
  closeFileTab: vi.fn(),
  openConversations: vi.fn(),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceView: () => ({ mode: mocks.mode, activePane: mocks.activePane }),
  useWorkspaceFileTabs: () => ({
    fileTabs: mocks.fileTabs,
    activeFileTabId: mocks.activeFileTabId,
    previewFileTabIds: new Set<string>(),
  }),
  useWorkspaceActions: () => ({
    switchFileTab: mocks.switchFileTab,
    closeFileTab: mocks.closeFileTab,
  }),
}))

vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({
    switchTab: mocks.switchTab,
    closeTab: mocks.closeTab,
  }),
  useTabStore: (sel: (s: { activeTabId: string | null }) => unknown) =>
    sel({ activeTabId: mocks.activeTabId }),
}))

vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({
    isConversations: mocks.isConversations,
    openConversations: mocks.openConversations,
  }),
}))

vi.mock("@/stores/tab-store", () => ({
  useVisibleConversationTabs: () => mocks.conversationTabs,
}))

vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (
    sel: (s: { allFolders: { id: number; name: string }[] }) => unknown
  ) => sel({ allFolders: [{ id: 1, name: "repo-one" }] }),
}))

vi.mock("@/hooks/use-conversation-attention", () => ({
  useAwaitingAnswer: () => null,
}))

// The file tab naming has its own tests with the strip; here only the switcher.
vi.mock("@/components/files/file-workspace-tab-bar", () => ({
  useFileTabLabel: (tab: FileWorkspaceTab) => ({
    displayTitle: tab.title,
    displayHint: tab.title,
    isBrowser: false,
    isDiff: false,
    isDirty: false,
    unloaded: false,
    sharedWith: null,
  }),
  FileTabIcon: () => null,
}))

import { MobileOpenTabsButton } from "./mobile-open-tabs-button"

function convTab(id: string, title: string): TabItem {
  return {
    id,
    title,
    folderId: 1,
    conversationId: 1,
    isPinned: true,
  } as unknown as TabItem
}

function fileTab(id: string, title: string): FileWorkspaceTab {
  return { id, title, kind: "file", path: `/r/${title}` } as FileWorkspaceTab
}

function renderButton() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileOpenTabsButton />
    </NextIntlClientProvider>
  )
}

describe("MobileOpenTabsButton", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.mode = "fusion"
    mocks.activePane = "conversation"
    mocks.isConversations = true
    mocks.conversationTabs = [convTab("c1", "Alpha"), convTab("c2", "Beta")]
    mocks.activeTabId = "c1"
    mocks.fileTabs = [
      fileTab("f1", "a.ts"),
      fileTab("f2", "b.ts"),
      fileTab("f3", "c.ts"),
    ]
    mocks.activeFileTabId = "f1"
  })

  it("lists the conversation tabs while a conversation is showing", () => {
    renderButton()
    const trigger = screen.getByRole("button", {
      name: "Open conversations (2)",
    })
    expect(trigger.textContent).toBe("2")
    fireEvent.click(trigger)
    expect(screen.getByText("Alpha")).toBeTruthy()
    expect(screen.getByText("Beta")).toBeTruthy()
    expect(screen.queryByText("a.ts")).toBeNull()

    fireEvent.click(screen.getByText("Beta"))
    expect(mocks.openConversations).toHaveBeenCalled()
    expect(mocks.switchTab).toHaveBeenCalledWith("c2")
    // Picking a row closes the list.
    expect(screen.queryByText("Alpha")).toBeNull()
  })

  it("lists the file tabs while the file view is showing", () => {
    mocks.activePane = "files"
    renderButton()
    const trigger = screen.getByRole("button", { name: "Open files (3)" })
    fireEvent.click(trigger)
    expect(screen.getByText("c.ts")).toBeTruthy()
    expect(screen.queryByText("Alpha")).toBeNull()

    fireEvent.click(screen.getByText("b.ts"))
    expect(mocks.switchFileTab).toHaveBeenCalledWith("f2")
  })

  it("follows conversation mode even if the files pane was last active", () => {
    mocks.mode = "conversation"
    mocks.activePane = "files"
    renderButton()
    expect(
      screen.getByRole("button", { name: "Open conversations (2)" })
    ).toBeTruthy()
  })

  it("closes a tab from its row without switching to it", () => {
    renderButton()
    fireEvent.click(
      screen.getByRole("button", { name: "Open conversations (2)" })
    )
    fireEvent.click(screen.getAllByRole("button", { name: "Close tab" })[1])
    expect(mocks.closeTab).toHaveBeenCalledWith("c2")
    expect(mocks.switchTab).not.toHaveBeenCalled()
  })

  it("closes when the screen swaps to the other view underneath it", () => {
    mocks.activePane = "files"
    const view = renderButton()
    fireEvent.click(screen.getByRole("button", { name: "Open files (3)" }))
    expect(screen.getByText("a.ts")).toBeTruthy()
    mocks.activePane = "conversation"
    view.rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileOpenTabsButton />
      </NextIntlClientProvider>
    )
    expect(screen.queryByText("a.ts")).toBeNull()
    expect(screen.queryByText("Alpha")).toBeNull()
  })

  it("shows an empty state with no tabs open", () => {
    mocks.conversationTabs = []
    renderButton()
    fireEvent.click(
      screen.getByRole("button", { name: "Open conversations (0)" })
    )
    expect(screen.getByText("No open conversations")).toBeTruthy()
  })
})
