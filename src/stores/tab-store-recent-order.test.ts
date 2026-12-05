import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { saveOpenedTabs } from "@/lib/api"
import {
  getRecentTabIdOrder,
  resetTabStore,
  subscribeRecentTabIdOrder,
  useTabStore,
  type TabItemInternal,
} from "./tab-store"

vi.mock("@/lib/api", () => ({
  listOpenedTabs: vi.fn(),
  saveOpenedTabs: vi.fn(),
  getFolderConversation: vi.fn(),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

function tab(n: number): TabItemInternal {
  return {
    id: `conv-1-claude_code-${n}`,
    kind: "conversation",
    folderId: 1,
    conversationId: n,
    agentType: "claude_code",
    title: `t${n}`,
    isPinned: true,
  }
}

beforeEach(() => {
  resetTabStore()
  useTabStore.setState({ rawTabs: [1, 2, 3, 4, 5, 6].map(tab) })
  vi.mocked(saveOpenedTabs).mockResolvedValue({
    accepted: true,
    version: 1,
    tabs: [],
  })
})

afterEach(() => {
  vi.clearAllMocks()
})

describe("recent tab activation order", () => {
  it("puts the most recently focused tab first", () => {
    useTabStore.getState().switchTab(tab(2).id)
    useTabStore.getState().switchTab(tab(5).id)

    expect(getRecentTabIdOrder().slice(0, 2)).toEqual([tab(5).id, tab(2).id])
  })

  it("moves a revisited tab back to the front instead of duplicating it", () => {
    useTabStore.getState().switchTab(tab(2).id)
    useTabStore.getState().switchTab(tab(5).id)
    useTabStore.getState().switchTab(tab(2).id)

    const order = getRecentTabIdOrder()
    expect(order[0]).toBe(tab(2).id)
    expect(order.filter((id) => id === tab(2).id)).toHaveLength(1)
  })

  it("keeps the snapshot reference stable while the order does not change", () => {
    useTabStore.getState().switchTab(tab(2).id)
    const first = getRecentTabIdOrder()
    // Same tab again: nothing to reorder, so the snapshot must not be replaced
    // (useSyncExternalStore would otherwise re-render every subscriber).
    useTabStore.getState().switchTab(tab(2).id)
    expect(getRecentTabIdOrder()).toBe(first)
  })

  it("notifies subscribers when the order changes", () => {
    const listener = vi.fn()
    const unsubscribe = subscribeRecentTabIdOrder(listener)
    useTabStore.getState().switchTab(tab(3).id)
    expect(listener).toHaveBeenCalledTimes(1)
    unsubscribe()
    useTabStore.getState().switchTab(tab(4).id)
    expect(listener).toHaveBeenCalledTimes(1)
  })

  it("caps the remembered order so it cannot grow with the tab count", () => {
    useTabStore.setState({
      rawTabs: Array.from({ length: 40 }, (_, i) => tab(i + 1)),
    })
    for (let n = 1; n <= 40; n++) {
      useTabStore.getState().switchTab(tab(n).id)
    }
    expect(getRecentTabIdOrder().length).toBeLessThanOrEqual(32)
    expect(getRecentTabIdOrder()[0]).toBe(tab(40).id)
  })
})
