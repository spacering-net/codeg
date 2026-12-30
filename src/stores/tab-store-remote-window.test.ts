import { beforeEach, describe, expect, it, vi } from "vitest"

import { listOpenedTabs } from "@/lib/api"
import {
  buildConversationDraftStorageKey,
  buildNewConversationDraftStorageKey,
  saveMessageInputDraft,
} from "@/lib/message-input-draft"
import { leafIds } from "@/lib/tab-group-layout"
import type { FolderDetail, OpenedTab } from "@/lib/types"

import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "./app-workspace-store"
import { resetTabStore, useTabStore } from "./tab-store"

const backend = vi.hoisted(() => ({ remote: null as string | null }))

vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  getActiveRemoteConnectionId: () => (backend.remote === null ? null : 1),
  getServerBaseUrl: () => backend.remote ?? "tauri://localhost",
}))
vi.mock("@/lib/api", () => ({
  listOpenedTabs: vi.fn(),
  saveOpenedTabs: vi.fn(),
  getFolderConversation: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

const HOST = "https://other.example"
const store = () => useTabStore.getState()
const draftIds = () =>
  store()
    .rawTabs.filter((tab) => tab.conversationId === null)
    .map((tab) => tab.id)

/** A window of the desktop app opens: its store is made as the page loads,
 *  and a remote window learns its backend only then. */
async function openWindow(remote: string | null) {
  backend.remote = null
  resetTabStore()
  store().setSideEffects({
    activateConversationPane: () => {},
    acpDisconnect: async () => {},
  })
  backend.remote = remote
  store().hydrate()
  await vi.waitFor(() => expect(store().tabsHydrated).toBe(true))
}

/** What a window that doesn't have the text in memory finds stored. */
const storedText = (draftKey: string, remote: string | null) =>
  localStorage.getItem(
    "codeg:message-input-draft:v1:" +
      (remote === null ? "" : `remote-${encodeURIComponent(remote)}:`) +
      draftKey
  )

beforeEach(async () => {
  localStorage.clear()
  resetAppWorkspaceStore()
  const folders = [
    { id: 1, name: "repo", path: "/repo" },
  ] as unknown as FolderDetail[]
  useAppWorkspaceStore.setState({ folders, allFolders: folders })
  vi.mocked(listOpenedTabs).mockResolvedValue({
    version: 1,
    items: [1, 2].map(
      (conversation_id, position) =>
        ({
          folder_id: 1,
          conversation_id,
          agent_type: "codex",
          is_pinned: true,
          is_active: position === 0,
          position,
        }) as OpenedTab
    ),
  })
})

// The desktop app's windows share one localStorage, and each backend numbers
// its folders and conversations from 1.
describe("a remote workspace's window next to the local one", () => {
  it("leaves the local drafts and their text alone", async () => {
    await openWindow(null)
    const mine = store().openNewConversationTab(1, "/repo").tabId
    const key = buildNewConversationDraftStorageKey(mine)
    saveMessageInputDraft(key, "not sent yet")

    await openWindow(HOST)
    expect(draftIds()).toEqual([])
    const theirs = store().openNewConversationTab(1, "/srv/repo").tabId

    await openWindow(null)
    expect(draftIds()).toEqual([mine])
    expect(storedText(key, null)).toContain("not sent yet")

    await openWindow(HOST)
    expect(draftIds()).toEqual([theirs])
  })

  it("has its own layout", async () => {
    await openWindow(null)
    store().splitTab("conv-2", "right", { move: true })
    const split = store().groupLayout

    await openWindow(HOST)
    expect(leafIds(store().groupLayout)).toHaveLength(1)
    store().openNewConversationTab(1, "/srv/repo")

    await openWindow(null)
    expect(store().groupLayout).toEqual(split)
  })

  it("keeps the text typed in a conversation of the same number apart", async () => {
    const key = buildConversationDraftStorageKey(2)
    await openWindow(null)
    saveMessageInputDraft(key, "for this computer")
    expect(storedText(key, null)).toContain("for this computer")
    expect(storedText(key, HOST)).toBeNull()

    await openWindow(HOST)
    saveMessageInputDraft(key, "for the other one")
    expect(storedText(key, HOST)).toContain("for the other one")
    expect(storedText(key, null)).toContain("for this computer")
  })
})
