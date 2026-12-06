import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "./app-workspace-store"
import { resetTabStore, useTabStore } from "./tab-store"
import type { AgentType, FolderDetail } from "@/lib/types"

vi.mock("@/lib/api", () => ({
  listOpenedTabs: vi.fn(),
  saveOpenedTabs: vi.fn(),
  getFolderConversation: vi.fn(),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

const AGENTS: AgentType[] = ["claude_code", "codex", "gemini", "open_code"]
const PICK: AgentType = "gemini"

const store = () => useTabStore.getState()

function setFolders(defaults: Record<number, AgentType | null>) {
  const folders = Object.entries(defaults).map(([id, agent]) => ({
    id: Number(id),
    name: `repo${id}`,
    path: `/repo${id}`,
    default_agent_type: agent,
  })) as unknown as FolderDetail[]
  useAppWorkspaceStore.setState({ folders, allFolders: folders })
}

function tab(id: string) {
  return store().rawTabs.find((t) => t.id === id)
}

/** Let a queued retarget land (it awaits a disconnect first). */
async function settle() {
  store().consumeDraftRetargets()
  await new Promise((resolve) => setTimeout(resolve, 0))
}

/** A draft in folder 1, switched to `PICK` by hand, then left for a
 *  conversation running another agent. */
function pickThenLeave() {
  const draft = store().openNewConversationTab(1, "/repo1").tabId
  store().confirmDraftAgent(draft, PICK)
  store().openTab(1, 11, "codex", true)
  return draft
}

beforeEach(() => {
  resetTabStore()
  resetAppWorkspaceStore()
  store().setAgentAvailability(AGENTS, true)
  store().setSideEffects({
    activateConversationPane: () => {},
    acpDisconnect: async () => {},
  })
  setFolders({ 1: null, 2: null })
})

describe("an agent picked by hand in a draft", () => {
  it("is still there when 'new conversation' returns to the draft", async () => {
    const draft = pickThenLeave()
    const opened = store().openNewConversationTab(1, "/repo1")
    expect(opened).toMatchObject({ tabId: draft, agentType: PICK })
    expect(store().draftRetargetRequests).toEqual([])
    await settle()
    expect(store().activeTabId).toBe(draft)
    expect(tab(draft)?.agentType).toBe(PICK)
  })

  it("outranks the default of the folder it was picked in", async () => {
    setFolders({ 1: "open_code", 2: null })
    const draft = pickThenLeave()
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(PICK)
    await settle()
    expect(tab(draft)?.agentType).toBe(PICK)
  })

  it("moves along to a folder with no default of its own, and stays picked", async () => {
    const draft = pickThenLeave()
    expect(store().openNewConversationTab(2, "/repo2").agentType).toBe(PICK)
    await settle()
    expect(tab(draft)).toMatchObject({ folderId: 2, agentType: PICK })

    store().openTab(1, 11, "codex", true)
    expect(store().openNewConversationTab(2, "/repo2").agentType).toBe(PICK)
  })

  it("gives way to another folder's default", async () => {
    setFolders({ 1: null, 2: "open_code" })
    const draft = pickThenLeave()
    store().openNewConversationTab(2, "/repo2")
    await settle()
    expect(tab(draft)).toMatchObject({ folderId: 2, agentType: "open_code" })
  })

  it("gives way to a forced agent and to the conversation it is opened from", async () => {
    const draft = pickThenLeave()
    expect(
      store().openNewConversationTab(1, "/repo1", { inheritFromActive: true })
        .agentType
    ).toBe("codex")
    await settle()
    expect(tab(draft)?.agentType).toBe("codex")
    // Replaced: the old pick no longer protects the agent that took its place.
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(
      "claude_code"
    )
    await settle()

    store().confirmDraftAgent(draft, PICK)
    expect(
      store().openNewConversationTab(1, "/repo1", { forceAgent: "codex" })
        .agentType
    ).toBe("codex")
  })

  it("outranks its folder's default even when opened from another conversation", async () => {
    // The conversation's agent would lose to the folder default, so it does not
    // displace the pick either: the pick outranks that default.
    setFolders({ 1: "open_code", 2: null })
    const draft = pickThenLeave()
    expect(
      store().openNewConversationTab(1, "/repo1", { inheritFromActive: true })
        .agentType
    ).toBe(PICK)
    await settle()
    expect(tab(draft)?.agentType).toBe(PICK)
  })

  it("is kept when a new chat reuses the draft", () => {
    const draft = pickThenLeave()
    const opened = store().openChatModeTab()
    expect(opened).toMatchObject({ tabId: draft, agentType: PICK })
    expect(tab(draft)).toMatchObject({ isChat: true, agentType: PICK })
  })

  it("is kept when a chat draft is reused for a folder", async () => {
    const draft = store().openChatModeTab().tabId
    store().confirmDraftAgent(draft, PICK)
    store().openTab(1, 11, "codex", true)
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(PICK)
    await settle()
    expect(tab(draft)).toMatchObject({ folderId: 1, agentType: PICK })
  })

  it("does not follow a closed chat draft's replacement into a folder with its own default", () => {
    setFolders({ 1: "open_code", 2: null })
    const draft = store().openChatModeTab().tabId
    store().confirmDraftAgent(draft, PICK)
    store().closeTab(draft)
    const replacement = store().rawTabs[0]
    expect(replacement).toMatchObject({ folderId: 1, conversationId: null })
    expect(replacement.agentPicked).toBeFalsy()
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(
      "open_code"
    )
  })

  it("follows a closed chat draft's replacement into a folder without a default", () => {
    const draft = store().openChatModeTab().tabId
    store().confirmDraftAgent(draft, PICK)
    store().closeTab(draft)
    const replacement = store().rawTabs[0]
    expect(replacement).toMatchObject({ folderId: 1, agentPicked: true })
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(PICK)
  })

  it("is dropped once that agent is no longer available", () => {
    pickThenLeave()
    store().setAgentAvailability(["claude_code", "codex"], true)
    expect(store().openNewConversationTab(1, "/repo1").agentType).toBe(
      "claude_code"
    )
  })

  it("is kept, and not made provisional, while the agent list is still loading", () => {
    const draft = pickThenLeave()
    store().setAgentAvailability([], false)
    store().openNewConversationTab(1, "/repo1")
    expect(tab(draft)).toMatchObject({
      agentType: PICK,
      agentTypeProvisional: false,
    })
  })

  it("does not include a default nobody picked: that draft follows the first agent", async () => {
    const draft = store().openNewConversationTab(1, "/repo1").tabId
    store().openTab(1, 11, "codex", true)
    store().setAgentAvailability(["open_code", "claude_code"], true)
    store().openNewConversationTab(1, "/repo1")
    await settle()
    expect(tab(draft)?.agentType).toBe("open_code")
  })

  it("ends with the send: the next draft starts from the defaults again", () => {
    const draft = store().openNewConversationTab(1, "/repo1").tabId
    store().confirmDraftAgent(draft, PICK)
    store().bindConversationTab(draft, 21, PICK, "sent")
    expect(tab(draft)?.agentPicked).toBeFalsy()
    const next = store().openNewConversationTab(1, "/repo1")
    expect(next.tabId).not.toBe(draft)
    expect(next.agentType).toBe("claude_code")
  })
})
