import { beforeEach, describe, expect, it, vi } from "vitest"

import { listOpenedTabs } from "@/lib/api"
import {
  popClosedTab,
  resetClosedTabStackForTests,
} from "@/lib/closed-tab-stack"
import type { FolderDetail } from "@/lib/types"

import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "./app-workspace-store"
import {
  resetDraftSourcesForTest,
  setDraftSource,
  useDraftSourcesStore,
} from "./draft-sources-store"
import { resetTabStore, useTabStore } from "./tab-store"

vi.mock("@/lib/api", () => ({
  listOpenedTabs: vi.fn(),
  saveOpenedTabs: vi.fn(),
  getFolderConversation: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

const STORED = "workspace:tab-groups:v1"
const store = () => useTabStore.getState()
const picks = () => useDraftSourcesStore.getState().picks

async function start() {
  resetTabStore()
  store().setSideEffects({
    activateConversationPane: () => {},
    acpDisconnect: async () => {},
  })
  store().hydrate()
  await vi.waitFor(() => expect(store().tabsHydrated).toBe(true))
}

/** Closes the window and opens it again. */
async function restart() {
  const stored = localStorage.getItem(STORED)!
  resetDraftSourcesForTest()
  localStorage.setItem(STORED, stored)
  await start()
}

beforeEach(async () => {
  localStorage.clear()
  resetClosedTabStackForTests()
  resetAppWorkspaceStore()
  resetDraftSourcesForTest()
  const folders = [
    { id: 1, name: "repo", path: "/repo" },
  ] as unknown as FolderDetail[]
  useAppWorkspaceStore.setState({ folders, allFolders: folders })
  vi.mocked(listOpenedTabs).mockResolvedValue({ version: 1, items: [] })
  await start()
})

describe("the source picked for a draft", () => {
  it("is the draft's again after a restart", async () => {
    const draft = store().openNewConversationTab(1, "/repo").tabId
    setDraftSource(draft, "codex@work")
    await restart()
    expect(store().rawTabs.map(({ id }) => id)).toContain(draft)
    expect(picks()).toEqual({ [draft]: "codex@work" })
  })

  it("isn't made up for a draft without a pick", async () => {
    const draft = store().openNewConversationTab(1, "/repo").tabId
    await restart()
    expect(store().rawTabs.map(({ id }) => id)).toContain(draft)
    expect(picks()).toEqual({})
  })

  it("is dropped where the stored one isn't one", async () => {
    const draft = store().openNewConversationTab(1, "/repo").tabId
    setDraftSource(draft, "codex@work")
    const stored = JSON.parse(localStorage.getItem(STORED)!)
    stored.drafts[0].source = "@"
    localStorage.setItem(STORED, JSON.stringify(stored))
    await restart()
    expect(store().rawTabs.map(({ id }) => id)).toContain(draft)
    expect(picks()).toEqual({})
  })

  it("is remembered with a closed draft and its agent", () => {
    store().openTab(1, 7, "claude_code", true, "Kept")
    const { tabId, agentType } = store().openNewConversationTab(1, "/repo")
    setDraftSource(tabId, "codex@work")
    store().closeTab(tabId)
    expect(popClosedTab()).toMatchObject({
      key: tabId,
      conversationId: null,
      agentType,
      source: "codex@work",
    })
  })

  it("goes to the draft that takes the place of the last one closed", () => {
    const draft = store().openNewConversationTab(1, "/repo").tabId
    setDraftSource(draft, "codex@work")
    store().closeTab(draft)
    const [next] = store().rawTabs
    expect(next.id).not.toBe(draft)
    expect(picks()[next.id]).toBe("codex@work")
  })
})
