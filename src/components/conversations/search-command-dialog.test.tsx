import { act, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { SearchCommandDialog } from "./search-command-dialog"
import { useConversationSearchJumpStore } from "@/stores/conversation-search-jump-store"
import type { ConversationSearchResponse } from "@/lib/types"
import enMessages from "@/i18n/messages/en.json"

const workspace = vi.hoisted(() => ({
  activeFolderId: null as number | null,
  conversations: [] as {
    folder_id: number
    agent_type: string
    kind?: string
  }[],
  folders: [] as {
    id: number
    name: string
    alias?: string | null
    kind?: string
  }[],
}))

const apiMocks = vi.hoisted(() => ({
  searchConversations: vi.fn(
    async (): Promise<ConversationSearchResponse> => ({
      hits: [],
      index_status: {
        indexed_conversations: 0,
        total_conversations: 0,
        indexed_turns: 0,
        is_indexing: false,
      },
    })
  ),
}))

const tabMocks = vi.hoisted(() => ({
  openTab: vi.fn(),
  openConversations: vi.fn(),
}))

vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))

vi.mock("@/lib/api", () => ({
  searchConversations: apiMocks.searchConversations,
}))

vi.mock("@/contexts/tab-context", () => ({
  useTabActions: () => ({ openTab: tabMocks.openTab }),
}))

vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ openConversations: tabMocks.openConversations }),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceActions: () => ({ openFilePreview: vi.fn() }),
}))

vi.mock("@/contexts/aux-panel-context", () => ({
  useAuxPanelContext: () => ({ revealInFileTree: vi.fn() }),
  useOptionalAuxPanelContext: () => null,
  useOptionalAuxPanelTabs: () => null,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({
    activeFolder: null,
    activeFolderId: workspace.activeFolderId,
  }),
}))

vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: (selector: (s: unknown) => unknown) =>
    selector({
      conversations: workspace.conversations,
      folders: workspace.folders,
      allFolders: workspace.folders,
    }),
}))

const fileTree = vi.hoisted(() => ({ reset: vi.fn() }))

vi.mock("@/hooks/use-file-tree", () => ({
  useFileTree: () => ({ allFiles: [], loading: false, reset: fileTree.reset }),
}))

function dialog(open: boolean) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SearchCommandDialog open={open} onOpenChange={() => {}} />
    </NextIntlClientProvider>
  )
}

function renderDialog() {
  return render(dialog(true))
}

describe("SearchCommandDialog", () => {
  beforeEach(() => {
    workspace.activeFolderId = null
    workspace.conversations = []
    workspace.folders = []
    fileTree.reset.mockReset()
    apiMocks.searchConversations.mockReset()
    apiMocks.searchConversations.mockResolvedValue({
      hits: [],
      index_status: {
        indexed_conversations: 0,
        total_conversations: 0,
        indexed_turns: 0,
        is_indexing: false,
      },
    })
    tabMocks.openTab.mockReset()
    tabMocks.openConversations.mockReset()
    useConversationSearchJumpStore.getState().clearJump()
  })

  it("opens with the cursor in the search box, so typing searches", async () => {
    const user = userEvent.setup()
    renderDialog()

    const input = await screen.findByPlaceholderText(
      enMessages.Folder.search.placeholder
    )
    expect(input).toHaveFocus()

    await user.keyboard("auth")
    expect(input).toHaveValue("auth")
  })

  it("keeps the cursor in the search box when switching tabs", async () => {
    const user = userEvent.setup()
    renderDialog()

    await user.click(
      screen.getByRole("button", { name: enMessages.Folder.search.tabFiles })
    )

    expect(
      await screen.findByPlaceholderText(
        enMessages.Folder.search.filePlaceholder
      )
    ).toHaveFocus()
  })

  it("keeps the cursor in the search box when picking an agent filter", async () => {
    workspace.activeFolderId = 1
    workspace.conversations = [
      { folder_id: 1, agent_type: "claude_code" },
      { folder_id: 1, agent_type: "codex" },
    ]
    const user = userEvent.setup()
    renderDialog()

    const input = await screen.findByPlaceholderText(
      enMessages.Folder.search.placeholder
    )
    await user.click(screen.getByRole("button", { name: "Codex" }))
    expect(input).toHaveFocus()

    await user.click(
      screen.getByRole("button", { name: enMessages.Folder.search.allAgents })
    )
    expect(input).toHaveFocus()
  })

  it("pulls the cursor back when the chat composer behind it takes focus", async () => {
    const composer = document.createElement("textarea")
    document.body.appendChild(composer)
    try {
      const user = userEvent.setup()
      renderDialog()

      const input = await screen.findByPlaceholderText(
        enMessages.Folder.search.placeholder
      )
      act(() => composer.focus())
      expect(input).toHaveFocus()

      await user.keyboard("auth")
      expect(input).toHaveValue("auth")
      expect(composer).toHaveValue("")
    } finally {
      composer.remove()
    }
  })

  it("asks for a native snapshot newer than each opening once it closes", () => {
    const { rerender } = render(dialog(false))
    expect(fileTree.reset).toHaveBeenLastCalledWith(true)
    rerender(dialog(true))
    fileTree.reset.mockClear()
    rerender(dialog(false))
    expect(fileTree.reset).toHaveBeenCalledExactlyOnceWith(true)
  })

  it("renders body search snippets without title-only filtering and queues jump on click", async () => {
    apiMocks.searchConversations.mockResolvedValue({
      hits: [
        {
          conversation: {
            id: 99,
            folder_id: 7,
            title: "Unrelated session title",
            title_locked: false,
            agent_type: "claude_code",
            status: "completed",
            kind: "regular",
            model: null,
            git_branch: null,
            external_id: null,
            message_count: 6,
            child_count: 0,
            created_at: "2026-12-15T00:00:00Z",
            updated_at: "2026-12-15T01:00:00Z",
            pinned_at: null,
          },
          folder_name: "codeg",
          title_matched: false,
          external_id_matched: false,
          snippets: [
            {
              turn_index: 4,
              turn_id: "turn-4",
              role: "assistant",
              snippet: "Fixed the [[mark]]timeout[[/mark]] error in login",
            },
          ],
        },
      ],
      index_status: {
        indexed_conversations: 10,
        total_conversations: 10,
        indexed_turns: 42,
        is_indexing: false,
      },
    })

    const user = userEvent.setup()
    renderDialog()

    await user.keyboard("timeout")

    await waitFor(() => {
      expect(apiMocks.searchConversations).toHaveBeenCalledWith(
        expect.objectContaining({
          query: "timeout",
          scope: "all",
          folder_id: null,
        })
      )
    })

    expect(
      await screen.findByText("Unrelated session title")
    ).toBeInTheDocument()
    const mark = await screen.findByText("timeout")
    expect(mark.tagName).toBe("MARK")

    await user.click(mark)
    expect(tabMocks.openConversations).toHaveBeenCalled()
    expect(tabMocks.openTab).toHaveBeenCalledWith(7, 99, "claude_code", true)
    expect(useConversationSearchJumpStore.getState().target).toMatchObject({
      conversationId: 99,
      turnIndex: 4,
      turnId: "turn-4",
    })
  })
})
