import { beforeEach, describe, expect, it, vi } from "vitest"

import type { SessionView } from "@/lib/agent-contract"
import type { DbConversationSummary, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetDraftAccountsForTest,
  setDraftAccount,
} from "@/stores/draft-accounts-store"

import { accountOfTab } from "./conversation-account"

vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))

const WORK = "codex@work"
const tab = {
  id: "tab-1",
  agentType: "codex",
  folderId: 7,
  conversationId: 5,
  runtimeConversationId: -1,
}

function list(agent_instance?: string) {
  useAppWorkspaceStore.setState({
    conversations: [
      { id: 5, agent_instance },
    ] as unknown as DbConversationSummary[],
  })
}

beforeEach(() => {
  resetDraftAccountsForTest()
  resetConversationRuntimeStore()
  useAppWorkspaceStore.setState({ allFolders: [], conversations: [] })
})

describe("accountOfTab", () => {
  it("is the row's account, the default one for a row that names none", () => {
    list(WORK)
    expect(accountOfTab(tab)).toBe(WORK)
    list()
    expect(accountOfTab(tab)).toBe("codex")
  })

  it("is the live session's before the row's", () => {
    list("codex@old")
    useConversationRuntimeStore
      .getState()
      .actions.setTranscript(
        -1,
        transcriptFromSnapshot(
          { seq: 1, session: { instance: WORK } as SessionView },
          "conn-1"
        )
      )
    expect(accountOfTab(tab)).toBe(WORK)
  })

  it("is nobody's while nothing says it, never the default on a guess", () => {
    expect(accountOfTab(tab)).toBeNull()
    // A row just created: the pick it was created from.
    setDraftAccount("tab-1", WORK)
    expect(accountOfTab(tab)).toBe(WORK)
  })

  it("is what a draft is set to: its pick, else its folder's default", () => {
    const draft = { ...tab, conversationId: null }
    expect(accountOfTab(draft)).toBe("codex")
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 7, default_agent_instance: WORK },
      ] as unknown as FolderDetail[],
    })
    expect(accountOfTab(draft)).toBe(WORK)
    setDraftAccount("tab-1", "codex")
    expect(accountOfTab(draft)).toBe("codex")
  })
})
