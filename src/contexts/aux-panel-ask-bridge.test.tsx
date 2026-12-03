import { act, renderHook } from "@testing-library/react"
import { beforeEach, expect, it, vi } from "vitest"
import { AuxPanelProvider, useAuxPanelContext } from "./aux-panel-context"
import { useTabStore, type TabItem } from "@/stores/tab-store"
import { useAskConversationDrawerStore as askStore } from "@/stores/ask-conversation-drawer-store"
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolderId: 3 }),
}))
vi.mock("@/hooks/use-platform", () => ({ detectPlatform: () => "macos" }))
vi.mock("@/lib/platform", () => ({ isDesktop: () => false }))
beforeEach(() => {
  localStorage.clear()
  askStore.setState({
    targets: {},
    activeByParent: {},
    target: null,
    discardArmed: false,
  })
})
it("reveals ask and activates the tiled source parent without changing the user's width", () => {
  const tabs = [1, 2].map(
    (id): TabItem => ({
      id: `tab-${id}`,
      kind: "conversation",
      conversationId: id,
      folderId: 3,
      agentType: "codex",
      title: "Main",
      isPinned: false,
    })
  )
  const switchTab = vi.fn((id: string) =>
    useTabStore.setState({ activeTabId: id })
  )
  const original = useTabStore.getState().switchTab
  useTabStore.setState({ tabs, activeTabId: "tab-1", switchTab })
  try {
    const { result } = renderHook(() => useAuxPanelContext(), {
      wrapper: AuxPanelProvider,
    })
    act(() => result.current.setWidth(612))
    act(() =>
      askStore.getState().openNew({
        parentConversationId: 2,
        agentType: "codex",
        folderId: 3,
        workingDir: "/repo",
      })
    )
    expect(result.current.isOpen).toBe(true)
    expect(result.current.activeTab).toBe("ask")
    expect(useTabStore.getState().activeTabId).toBe("tab-2")
    expect(result.current.width).toBe(612)
    act(() => askStore.getState().close())
    expect(result.current.isOpen).toBe(false)
    expect(askStore.getState().activeByParent[2]).toBeDefined()
  } finally {
    useTabStore.setState({ switchTab: original })
  }
})
