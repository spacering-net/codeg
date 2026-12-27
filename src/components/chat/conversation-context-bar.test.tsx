import { render, screen, cleanup, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import {
  ConversationFolderBranchPicker,
  ConversationHeaderFolderPicker,
} from "./conversation-context-bar"
import { decorPartOf } from "@/lib/theme-decor/test-parts"
import type { FolderDetail } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

// ---------------------------------------------------------------------------
// Mocks. The header folder picker reads the tab store + tab actions and renders
// the shared FolderPicker (cmdk); the folder-display helpers run for real.
// ---------------------------------------------------------------------------

const openNewConversationTab = vi.fn()
const openChatModeTab = vi.fn()

vi.mock("@/components/layout/branch-dropdown", () => ({
  BranchDropdown: () => null,
}))

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

// Tab state, mutated per test before render. Workspace state (folders /
// branches) is seeded into the real zustand store in beforeEach.
let tabs: Array<{
  id: string
  folderId: number
  conversationId: number | null
  isChat?: boolean
}> = []
let activeTabId: string | null = null

vi.mock("@/contexts/tab-context", () => ({
  useTabStore: (
    selector: (s: {
      tabs: typeof tabs
      activeTabId: typeof activeTabId
    }) => unknown
  ) => selector({ tabs, activeTabId }),
  useTabActions: () => ({
    openNewConversationTab,
    openChatModeTab,
  }),
}))

function mkFolder(p: Partial<FolderDetail> & { id: number }): FolderDetail {
  return {
    name: `folder-${p.id}`,
    path: `/repo/folder-${p.id}`,
    git_branch: null,
    default_agent_type: null,
    last_opened_at: "2026-01-01T00:00:00Z",
    sort_order: p.id,
    color: "blue",
    parent_id: null,
    kind: "regular",
    alias: null,
    group_id: null,
    ...p,
  }
}

const repo = mkFolder({
  id: 1,
  name: "repo",
  path: "/repo",
  git_branch: "main",
})

beforeEach(() => {
  openNewConversationTab.mockClear()
  openChatModeTab.mockClear()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: [repo],
    allFolders: [repo],
    branches: new Map([[1, "main"]]),
  })
})

afterEach(() => cleanup())

// The conversation header renders the owning folder as a STATIC breadcrumb —
// folder (and chat-mode) switching moved to the below-composer picker row, so
// the header never opens a popover, even for a draft. `next-intl` is mocked to
// echo keys, so a translated label like the chat-mode item reads back as its key.
describe("ConversationHeaderFolderPicker", () => {
  it("renders a draft's folder name as a static (non-switchable) breadcrumb", async () => {
    const other = mkFolder({ id: 2, name: "other-repo", path: "/repo/other" })
    useAppWorkspaceStore.setState({
      folders: [repo, other],
      allFolders: [repo, other],
    })
    tabs = [{ id: "tab-draft", folderId: 1, conversationId: null }]
    activeTabId = "tab-draft"

    const user = userEvent.setup()
    render(<ConversationHeaderFolderPicker tabId="tab-draft" />)
    // Even a draft is static now: clicking the label opens no folder list, so
    // the other repo is unreachable and no switch fires.
    await user.click(screen.getByRole("button", { name: /repo/ }))
    expect(screen.queryByText("other-repo")).toBeNull()
    expect(openNewConversationTab).not.toHaveBeenCalled()
  })

  it("renders a static (non-switchable) chip for an existing conversation", async () => {
    const other = mkFolder({ id: 2, name: "other-repo", path: "/repo/other" })
    useAppWorkspaceStore.setState({
      folders: [repo, other],
      allFolders: [repo, other],
    })
    tabs = [{ id: "tab-1", folderId: 1, conversationId: 42 }]
    activeTabId = "tab-1"

    const user = userEvent.setup()
    render(<ConversationHeaderFolderPicker tabId="tab-1" />)
    await user.click(screen.getByRole("button", { name: /repo/ }))
    // Non-editable: clicking opens no folder list, so the other repo is
    // unreachable and no switch fires.
    expect(screen.queryByText("other-repo")).toBeNull()
    expect(openNewConversationTab).not.toHaveBeenCalled()
  })

  it("shows the chat-mode label for a folderless chat tab", () => {
    tabs = [
      { id: "tab-chat", folderId: 999, conversationId: null, isChat: true },
    ]
    activeTabId = "tab-chat"

    render(<ConversationHeaderFolderPicker tabId="tab-chat" />)
    expect(screen.getByRole("button", { name: /chatModeLabel/ })).toBeTruthy()
  })
})

describe("ConversationFolderBranchPicker on the phone", () => {
  const other = mkFolder({
    id: 2,
    name: "other-repo",
    path: "/work/clients/acme/other-repo",
    alias: "Acme",
  })

  async function openSheet() {
    useAppWorkspaceStore.setState({
      folders: [repo, other],
      allFolders: [repo, other],
    })
    tabs = [{ id: "tab-draft", folderId: 1, conversationId: null }]
    activeTabId = "tab-draft"
    const user = userEvent.setup()
    render(
      <MobileUiProvider>
        <ConversationFolderBranchPicker tabId="tab-draft" />
      </MobileUiProvider>
    )
    await user.click(screen.getByRole("button", { name: "repo" }))
    const sheet = await screen.findByRole("dialog", { name: "folderTitle" })
    return { user, sheet }
  }

  it("opens a sheet to search the folders in, the keyboard down", async () => {
    const { user, sheet } = await openSheet()
    expect(sheet).toHaveAttribute("data-slot", "drawer-popup")
    const search = within(sheet).getByRole("textbox")
    expect(search).not.toHaveFocus()
    const chosen = within(sheet).getByRole("button", { current: true })
    expect(chosen).toHaveTextContent("/repo")
    expect(decorPartOf(search, "field")).not.toBeNull()
    expect(decorPartOf(chosen, "menuItem", "active")).toBe(chosen)

    await user.type(search, "acme other")
    expect(within(sheet).queryByRole("button", { current: true })).toBeNull()
    await user.click(within(sheet).getByRole("button", { name: /other-repo/ }))
    expect(openNewConversationTab).toHaveBeenCalledWith(
      2,
      "/work/clients/acme/other-repo",
      { inheritFromActive: true, retargetTabId: "tab-draft" }
    )
    expect(screen.queryByRole("dialog")).toBeNull()
  })

  it("keeps the chat mode in reach whatever is searched", async () => {
    const { user, sheet } = await openSheet()
    await user.type(within(sheet).getByRole("textbox"), "nothing like it")
    expect(sheet).toHaveTextContent("noFolders")
    const chat = within(sheet).getByRole("button", { name: "chatModeLabel" })
    expect(decorPartOf(chat, "menuItem")).toBe(chat)
    await user.click(chat)
    expect(openChatModeTab).toHaveBeenCalledWith({ retargetTabId: "tab-draft" })
  })
})
