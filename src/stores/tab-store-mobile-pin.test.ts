import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "./app-workspace-store"
import {
  __setTabStoreLocalModeForTests,
  resetTabStore,
  useTabStore,
} from "./tab-store"
import type { FolderDetail } from "@/lib/types"

vi.mock("@/lib/api", () => ({
  listOpenedTabs: vi.fn(),
  saveOpenedTabs: vi.fn(),
  getFolderConversation: vi.fn(),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

const folder = {
  id: 1,
  name: "repo",
  path: "/repo",
} as unknown as FolderDetail

const originalMatchMedia = window.matchMedia

function setViewport(mobile: boolean) {
  window.matchMedia = ((query: string) => ({
    matches: mobile && query === "(max-width: 767px)",
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
}

function openUnpinned(conversationId: number) {
  useTabStore.getState().openTab(1, conversationId, "claude_code", false)
}

function tabs() {
  return useTabStore
    .getState()
    .rawTabs.map((tab) => ({ id: tab.conversationId, pinned: tab.isPinned }))
}

beforeEach(() => {
  resetTabStore()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({ folders: [folder], allFolders: [folder] })
})

afterEach(() => {
  window.matchMedia = originalMatchMedia
  __setTabStoreLocalModeForTests(false)
})

describe("opening a conversation without pinning", () => {
  it("keeps the desktop preview: the next open replaces it", () => {
    setViewport(false)
    openUnpinned(1)
    openUnpinned(2)
    expect(tabs()).toEqual([{ id: 2, pinned: false }])
  })

  it("pins on a phone, where there is no second click to do it", () => {
    setViewport(true)
    openUnpinned(1)
    openUnpinned(2)
    expect(tabs()).toEqual([
      { id: 1, pinned: true },
      { id: 2, pinned: true },
    ])
  })

  it("pins an already-open preview when it is opened again on a phone", () => {
    setViewport(false)
    openUnpinned(1)
    setViewport(true)
    openUnpinned(1)
    expect(tabs()).toEqual([{ id: 1, pinned: true }])
  })

  it("pins in the touch UI at any width", () => {
    setViewport(false)
    __setTabStoreLocalModeForTests(true)
    openUnpinned(1)
    openUnpinned(2)
    expect(tabs()).toEqual([
      { id: 1, pinned: true },
      { id: 2, pinned: true },
    ])
  })
})
