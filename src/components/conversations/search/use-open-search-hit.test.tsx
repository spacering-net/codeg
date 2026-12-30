import { act, renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type { DbConversationSummary } from "@/lib/types"
import {
  selectedAsk,
  useAskConversationStore,
} from "@/stores/ask-conversation-store"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"
import { conversationRow, messageHit, titleHit } from "./test-fixtures"

const app = vi.hoisted(() => ({
  openTab: vi.fn(),
  openConversations: vi.fn(),
  getFolderConversation: vi.fn(),
  warning: vi.fn(),
  conversations: [] as unknown[],
}))

vi.mock("sonner", () => ({ toast: { warning: app.warning } }))
vi.mock("@/lib/api", () => ({
  getFolderConversation: app.getFolderConversation,
}))
vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: app.openTab }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: app.openConversations }),
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: {
    getState: () => ({
      conversations: app.conversations,
      allFolders: [{ id: 5, path: "/repo/asked" }],
    }),
  },
}))

import { useOpenSearchHit } from "./use-open-search-hit"

const MAIN = conversationRow(7, { folder_id: 3, agent_type: "claude_code" })
const ASK: Partial<DbConversationSummary> = {
  kind: "ask",
  parent_id: MAIN.id,
  folder_id: 5,
}

function opener() {
  const { result } = renderHook(() => useOpenSearchHit(), {
    wrapper: ({ children }: { children: ReactNode }) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {children}
      </NextIntlClientProvider>
    ),
  })
  return result.current
}

/** The conversation and message a jump waits for. */
function jump() {
  const waiting = useConversationJumpStore.getState().jump
  return waiting && [waiting.conversationId, waiting.target]
}

describe("useOpenSearchHit", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    app.conversations = [MAIN]
    useConversationJumpStore.setState({ jump: null })
    useAskConversationStore.getState().reset()
  })

  it("opens a conversation at the message that has the words", () => {
    // The jump is there as the tab opens.
    app.openTab.mockImplementationOnce(() => {
      expect(jump()).toEqual([1, { matchId: 100 }])
    })
    opener()(messageHit(1))
    expect(app.openConversations).toHaveBeenCalled()
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(1, 1, "codex", true)
  })

  it("jumps too when the title has the words as well", () => {
    opener()({ ...messageHit(1), title_matched: true })
    expect(jump()).toEqual([1, { matchId: 100 }])
  })

  it("just opens one whose title alone has them", () => {
    opener()(titleHit(1))
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(1, 1, "codex", true)
    expect(jump()).toBeNull()
  })

  it("opens an ask in the panel beside its main conversation", () => {
    opener()(messageHit(9, {}, ASK))
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(
      3,
      7,
      "claude_code",
      true
    )
    expect(
      selectedAsk(useAskConversationStore.getState(), MAIN.id)
    ).toMatchObject({
      kind: "ask",
      parentConversationId: 7,
      conversationId: 9,
      agentType: "codex",
      folderId: 5,
      workingDir: "/repo/asked",
    })
    expect(jump()).toEqual([9, { matchId: 900 }])
  })

  it("reads a main conversation that isn't in the list", async () => {
    app.conversations = []
    app.getFolderConversation.mockResolvedValue({ summary: MAIN })
    const open = opener()
    await act(async () => open(titleHit(9, ASK)))
    expect(app.getFolderConversation).toHaveBeenCalledWith(7, { tailTurns: 1 })
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(
      3,
      7,
      "claude_code",
      true
    )
    expect(
      selectedAsk(useAskConversationStore.getState(), MAIN.id)
    ).toMatchObject({
      conversationId: 9,
    })
  })

  it("gives an ask a tab when its main conversation can't be read", async () => {
    app.conversations = []
    app.getFolderConversation.mockRejectedValue(new Error("gone"))
    const open = opener()
    await act(async () => open(messageHit(9, {}, ASK)))
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(5, 9, "codex", true)
    expect(selectedAsk(useAskConversationStore.getState(), MAIN.id)).toBeNull()
    expect(jump()).toEqual([9, { matchId: 900 }])
  })

  it("drops an ask still being looked up when another result is opened", async () => {
    app.conversations = []
    let answer!: (detail: { summary: DbConversationSummary }) => void
    app.getFolderConversation.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const open = opener()
    open(messageHit(9, {}, ASK))
    open(messageHit(1))
    await act(async () => answer({ summary: MAIN }))
    expect(app.openTab).toHaveBeenCalledExactlyOnceWith(1, 1, "codex", true)
    expect(selectedAsk(useAskConversationStore.getState(), MAIN.id)).toBeNull()
    expect(jump()).toEqual([1, { matchId: 100 }])
  })

  it("leaves everything in place while the panel holds an unsent question", () => {
    useAskConversationStore.getState().openNew({
      parentConversationId: MAIN.id,
      agentType: "codex",
      folderId: 1,
      workingDir: null,
      initialSend: {
        draft: {
          blocks: [{ type: "text", text: "why?" }],
          displayText: "why?",
        },
        modeId: null,
      },
    })
    const open = opener()
    open(messageHit(9, {}, ASK))
    expect(app.warning).toHaveBeenCalledWith(
      enMessages.Folder.askConversations.pendingFirstMessage
    )
    expect(app.openTab).not.toHaveBeenCalled()
    expect(jump()).toBeNull()

    // Again, it is meant.
    open(messageHit(9, {}, ASK))
    expect(app.openTab).toHaveBeenCalledOnce()
    expect(
      selectedAsk(useAskConversationStore.getState(), MAIN.id)
    ).toMatchObject({
      conversationId: 9,
    })
  })
})
