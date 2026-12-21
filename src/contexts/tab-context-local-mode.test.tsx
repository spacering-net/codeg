import { act, render, screen } from "@testing-library/react"
import { useEffect } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { TabProvider, useTabContext } from "@/contexts/tab-context"
import { TABS_CHANGED_EVENT } from "@/lib/types"
import type { AgentType, FolderDetail, TabsChanged } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  __setTabStoreLocalModeForTests,
  resetTabStore,
  useTabStore,
} from "@/stores/tab-store"
import { resetFolderTabsStore } from "@/stores/folder-tabs-store"

const listOpenedTabsMock = vi.fn()
const saveOpenedTabsMock = vi.fn()
const subscribeMock = vi.fn()
const onTransportReconnectMock = vi.fn()
const saveLastActiveContextMock = vi.fn()
const clearLastActiveContextMock = vi.fn()

vi.mock("next-intl", () => {
  const t = (key: string) => key
  return { useTranslations: () => t }
})

vi.mock("@/lib/api", () => ({
  listOpenedTabs: (...args: unknown[]) => listOpenedTabsMock(...args),
  saveOpenedTabs: (...args: unknown[]) => saveOpenedTabsMock(...args),
  getFolderConversation: () => new Promise(() => {}),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: (...args: unknown[]) => subscribeMock(...args),
  onTransportReconnect: (...args: unknown[]) =>
    onTransportReconnectMock(...args),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceActions: () => ({ activateConversationPane: vi.fn() }),
}))

vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => ({ disconnect: vi.fn() }),
}))

vi.mock("@/hooks/use-sorted-available-agents", () => ({
  useSortedAvailableAgents: () => ({
    sortedTypes: ["codex", "claude_code"] satisfies AgentType[],
    fresh: true,
  }),
}))

vi.mock("@/lib/last-active-context-storage", () => ({
  loadLastActiveContext: () => null,
  saveLastActiveContext: (...args: unknown[]) =>
    saveLastActiveContextMock(...args),
  clearLastActiveContext: () => clearLastActiveContextMock(),
}))

const TAB_GROUPS_STORAGE_KEY = "workspace:tab-groups:v1"

const folders: FolderDetail[] = [
  {
    id: 1,
    name: "repo",
    path: "/repo",
    git_branch: null,
    default_agent_type: "codex",
    last_opened_at: "2026-05-24T00:00:00Z",
    sort_order: 0,
    color: "blue",
    parent_id: null,
    kind: "regular",
    alias: null,
    group_id: null,
  },
]

let ctx: ReturnType<typeof useTabContext> | null = null

function Probe() {
  const value = useTabContext()
  useEffect(() => {
    ctx = value
  }, [value])
  return (
    <output data-testid="tabs">{value.tabs.map((t) => t.id).join()}</output>
  )
}

function seed(local: boolean, blob?: unknown) {
  resetFolderTabsStore()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    conversations: [],
    conversationsLoading: false,
    folders,
    allFolders: folders,
    foldersHydrated: true,
  })
  localStorage.clear()
  if (blob !== undefined) {
    localStorage.setItem(TAB_GROUPS_STORAGE_KEY, JSON.stringify(blob))
  }
  __setTabStoreLocalModeForTests(local)
  resetTabStore()
}

beforeEach(() => {
  vi.clearAllMocks()
  ctx = null
  listOpenedTabsMock.mockResolvedValue({ version: 3, items: [] })
  saveOpenedTabsMock.mockResolvedValue({ accepted: true, version: 4, tabs: [] })
  subscribeMock.mockResolvedValue(() => {})
  onTransportReconnectMock.mockReturnValue(() => {})
})

afterEach(() => {
  vi.useRealTimers()
  __setTabStoreLocalModeForTests(false)
})

describe("TabProvider in local mode (the phone UI)", () => {
  it("never reads, writes or listens to the shared tab set", async () => {
    vi.useFakeTimers()
    seed(true)
    render(
      <TabProvider sync="local">
        <Probe />
      </TabProvider>
    )
    await act(async () => {
      await vi.runOnlyPendingTimersAsync()
    })
    expect(useTabStore.getState().tabsHydrated).toBe(true)

    act(() => {
      ctx?.openTab(1, 11, "codex", true, "First")
      ctx?.openTab(1, 12, "codex", false, "Second")
    })
    let draftId = ""
    act(() => {
      draftId = ctx!.openNewConversationTab(1, "/repo").tabId
    })
    act(() => {
      ctx?.bindConversationTab(draftId, 13, "codex", "Third")
      ctx?.pinTab("conv-1-codex-12")
      ctx?.switchTab("conv-1-codex-11")
      ctx?.closeTab("conv-1-codex-12")
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000)
    })

    expect(
      useTabStore.getState().rawTabs.map((tab) => tab.conversationId)
    ).toEqual([11, 13])
    expect(listOpenedTabsMock).not.toHaveBeenCalled()
    expect(saveOpenedTabsMock).not.toHaveBeenCalled()
    expect(
      subscribeMock.mock.calls.some(([event]) => event === TABS_CHANGED_EVENT)
    ).toBe(false)
    expect(localStorage.getItem(TAB_GROUPS_STORAGE_KEY)).toBeNull()
    expect(saveLastActiveContextMock).not.toHaveBeenCalled()
    expect(clearLastActiveContextMock).not.toHaveBeenCalled()
  })

  it("ignores other clients' tab changes", async () => {
    seed(true)
    render(
      <TabProvider sync="local">
        <Probe />
      </TabProvider>
    )
    const change: TabsChanged = {
      version: 9,
      origin: "other",
      tabs: [
        {
          folder_id: 1,
          conversation_id: 99,
          agent_type: "codex",
          is_active: true,
          is_pinned: true,
          position: 0,
        },
      ] as TabsChanged["tabs"],
    }
    act(() => {
      useTabStore.getState().handleTabsChanged(change)
    })
    await act(async () => {
      await useTabStore.getState().refetchTabs()
    })
    expect(useTabStore.getState().rawTabs).toEqual([])
    expect(listOpenedTabsMock).not.toHaveBeenCalled()
  })

  it("starts blank instead of restoring the desktop's layout and drafts", () => {
    seed(true, {
      layout: { kind: "leaf", id: "g-desktop" },
      assignments: { "draft-1": "g-desktop" },
      drafts: [{ id: "draft-1", folderId: 1, agentType: "codex" }],
      activeDraft: "draft-1",
    })
    render(
      <TabProvider sync="local">
        <Probe />
      </TabProvider>
    )
    expect(useTabStore.getState().rawTabs).toEqual([])
    expect(useTabStore.getState().groupOf).toEqual({})
  })

  it("leaves no tab behind when the last one closes", () => {
    seed(true)
    render(
      <TabProvider sync="local">
        <Probe />
      </TabProvider>
    )
    act(() => {
      ctx?.openTab(1, 11, "codex", true, "First")
    })
    act(() => {
      ctx?.closeTab("conv-1-codex-11")
    })
    expect(useTabStore.getState().rawTabs).toEqual([])
    expect(useTabStore.getState().activeTabId).toBeNull()
  })
})

describe("TabProvider in the wrong mode", () => {
  it("does not run the server lifecycle on a store set up for the phone", () => {
    seed(true)
    const reload = vi.fn()
    const original = window.location
    Object.defineProperty(window, "location", {
      configurable: true,
      value: { ...original, reload },
    })
    try {
      render(
        <TabProvider sync="server">
          <Probe />
        </TabProvider>
      )
      expect(screen.queryByTestId("tabs")).toBeNull()
      expect(reload).toHaveBeenCalledTimes(1)
      expect(subscribeMock).not.toHaveBeenCalled()
      expect(listOpenedTabsMock).not.toHaveBeenCalled()
    } finally {
      Object.defineProperty(window, "location", {
        configurable: true,
        value: original,
      })
    }
  })

  it("renders nothing and reloads when the store was set up for the other UI", () => {
    seed(false)
    const reload = vi.fn()
    const original = window.location
    Object.defineProperty(window, "location", {
      configurable: true,
      value: { ...original, reload },
    })
    try {
      render(
        <TabProvider sync="local">
          <Probe />
        </TabProvider>
      )
      expect(screen.queryByTestId("tabs")).toBeNull()
      expect(reload).toHaveBeenCalledTimes(1)
      // None of the tab lifecycle ran in the wrong mode.
      expect(listOpenedTabsMock).not.toHaveBeenCalled()
      expect(saveOpenedTabsMock).not.toHaveBeenCalled()
      expect(subscribeMock).not.toHaveBeenCalled()
      expect(useTabStore.getState().tabsHydrated).toBe(false)
      expect(localStorage.getItem(TAB_GROUPS_STORAGE_KEY)).toBeNull()
      expect(saveLastActiveContextMock).not.toHaveBeenCalled()
    } finally {
      Object.defineProperty(window, "location", {
        configurable: true,
        value: original,
      })
    }
  })
})
