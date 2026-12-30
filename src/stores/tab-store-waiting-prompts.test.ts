import { beforeEach, describe, expect, it, vi } from "vitest"

import type { QueuedMessage } from "@/hooks/use-message-queue"
import type { FolderDetail } from "@/lib/types"
import { draftOwner, type PromptOwner } from "@/lib/waiting-prompts"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "./app-workspace-store"
import { resetTabStore, useTabStore } from "./tab-store"
import {
  resetUnsentPrompts,
  selectQueued,
  selectUnsent,
  setQueuedPrompts,
  useUnsentPromptsStore,
} from "./unsent-prompts-store"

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

const DRAFT = draftOwner("new-1")

const message: QueuedMessage = {
  id: "a",
  draft: { blocks: [{ type: "text", text: "next" }], displayText: "next" },
  modeId: null,
}

const queued = (owner: PromptOwner) =>
  selectQueued(useUnsentPromptsStore.getState(), owner)
const unsent = (owner: PromptOwner) =>
  selectUnsent(useUnsentPromptsStore.getState(), owner).map((p) => p.opId)

beforeEach(() => {
  resetTabStore()
  resetAppWorkspaceStore()
  resetUnsentPrompts()
  localStorage.clear()
  useAppWorkspaceStore.setState({ folders: [folder], allFolders: [folder] })
  const tab = {
    kind: "conversation" as const,
    folderId: 1,
    agentType: "claude_code" as const,
    title: "tab",
    isPinned: true,
  }
  useTabStore.setState({
    rawTabs: [
      { ...tab, id: "conv-7", conversationId: 7 },
      { ...tab, id: "conv-8", conversationId: 8 },
      { ...tab, id: "new-1", conversationId: null },
    ],
    activeTabId: "conv-7",
  })
})

describe("the messages waiting in a tab", () => {
  it("wait as not sent once a conversation's tab is closed", () => {
    setQueuedPrompts(7, [message])
    setQueuedPrompts(8, [message])
    useTabStore.getState().closeTab("conv-8")
    expect(queued(8)).toEqual([])
    expect(unsent(8)).toEqual(["a"])
    // The tabs still open keep theirs.
    expect(queued(7)).toEqual([message])
    expect(unsent(7)).toEqual([])
  })

  it("wait as not sent when they come back after it closed", () => {
    const { rawTabs } = useTabStore.getState()
    useTabStore.getState().closeTab("conv-8")
    setQueuedPrompts(8, [message])
    expect(queued(8)).toEqual([])
    expect(unsent(8)).toEqual(["a"])
    // Opened again, it queues as before.
    useTabStore.setState({ rawTabs })
    setQueuedPrompts(8, [{ ...message, id: "b" }])
    expect(queued(8)).toHaveLength(1)
    expect(unsent(8)).toEqual(["a"])
  })

  it("go with a closed draft", () => {
    setQueuedPrompts(DRAFT, [message])
    useTabStore.getState().closeTab("new-1")
    expect(queued(DRAFT)).toEqual([])
    expect(unsent(DRAFT)).toEqual([])
  })

  it("go along when a draft becomes a conversation", () => {
    setQueuedPrompts(DRAFT, [message])
    useTabStore.getState().bindConversationTab("new-1", 9, "claude_code", "New")
    expect(queued(DRAFT)).toEqual([])
    expect(queued(9)).toEqual([message])
  })

  it("go with a deleted conversation", () => {
    setQueuedPrompts(8, [message])
    useTabStore.getState().closeTab("conv-8", { recordForReopen: false })
    useAppWorkspaceStore.getState().applyConversationRemove(8)
    expect(queued(8)).toEqual([])
    expect(unsent(8)).toEqual([])
  })
})
