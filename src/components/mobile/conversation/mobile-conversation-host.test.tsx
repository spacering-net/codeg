import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => {
  // The connection store, reduced to what the host reads.
  const conns = new Map<
    string,
    {
      status: string
      selectorsLocked?: boolean
      agentsAtWork: unknown[]
      agentsMail: boolean
      agentsAsks: boolean
    }
  >()
  const subs = new Map<string, Set<() => void>>()
  const store = {
    getConnection: (key: string) => conns.get(key),
    getConnectPending: () => undefined,
    subscribeKey: (key: string, cb: () => void) => {
      const set = subs.get(key) ?? new Set()
      set.add(cb)
      subs.set(key, set)
      return () => set.delete(cb)
    },
  }
  const setConnection = (
    key: string,
    conn: { status: string; selectorsLocked?: boolean } | undefined
  ) => {
    if (conn)
      conns.set(key, {
        agentsAtWork: [],
        agentsMail: false,
        agentsAsks: false,
        ...conn,
      })
    else conns.delete(key)
    for (const cb of [...(subs.get(key) ?? [])]) cb()
  }
  return {
    target: vi.fn(),
    updateStatus: vi.fn(),
    toastError: vi.fn(),
    toastInfo: vi.fn(),
    tree: null as CollabTree | null,
    stopAgent: vi.fn(async () => {}),
    deleteConversation: vi.fn(async (): Promise<string | null> => null),
    width: 0,
    terminalOpen: false,
    store,
    setConnection,
    resetConnections: () => {
      conns.clear()
      subs.clear()
    },
  }
})

vi.mock("@/components/conversations/conversation-detail-panel", () => ({
  ConversationTabView: (props: {
    tabId: string
    conversationId: number | null
    isActive: boolean
    isVisible: boolean
    workingDir?: string
  }) => (
    <div
      data-testid="tab-view"
      data-conversation={props.conversationId ?? "draft"}
      data-active={String(props.isActive)}
      data-visible={String(props.isVisible)}
      data-dir={props.workingDir ?? ""}
    />
  ),
}))
vi.mock("@/components/conversations/conversation-read-marker", () => ({
  ConversationReadMarker: ({ conversationId }: { conversationId: number }) => (
    <div data-testid="read-marker" data-conversation={conversationId} />
  ),
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  personalAgentConversationTarget: h.target,
  updateConversationStatus: h.updateStatus,
  stopCollabAgent: h.stopAgent,
  deleteConversation: h.deleteConversation,
  saveOpenedTabs: vi.fn(),
  listOpenedTabs: vi.fn(),
}))
vi.mock("sonner", () => ({
  toast: { error: h.toastError, info: h.toastInfo },
}))
vi.mock("@/hooks/use-collab-tree", () => ({ useCollabTree: () => h.tree }))
// The screen's width, as measured.
vi.mock("@/hooks/use-element-width", () => ({
  useElementWidth: () => [() => {}, h.width],
}))
// "Files & changes" itself has tests of its own; here, where it goes.
vi.mock("./mobile-files-drawer", () => ({
  MobileFilesDrawer: ({ open }: { open: boolean }) =>
    open ? <div data-testid="files-drawer" /> : null,
  MobileFilesColumn: ({ onClose }: { onClose: () => void }) => (
    <div data-testid="files-column">
      <button type="button" onClick={onClose}>
        unpin
      </button>
    </div>
  ),
}))
vi.mock("@/contexts/terminal-context", () => ({
  useOptionalTerminalContext: () => ({ isOpen: h.terminalOpen }),
}))
// The terminal's button: where it would open one.
vi.mock("../mobile-terminal-drawer", () => ({
  MobileTerminalButton: ({
    workingDir,
    folderId,
  }: {
    workingDir?: string | null
    folderId?: number
  }) => (
    <div
      data-testid="terminal-button"
      data-dir={workingDir ?? ""}
      data-folder={folderId}
    />
  ),
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useConnectionStore: () => h.store,
}))
vi.mock("@/components/conversations/use-conversation-export", () => ({
  useConversationExport: () => ({
    exportMarkdown: vi.fn(),
    exportHtml: vi.fn(),
    exportImage: vi.fn(),
  }),
  hasExportableTranscript: () => false,
}))

import enMessages from "@/i18n/messages/en.json"
import type { CollabTree } from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import {
  __resetTabQueuedWorkForTests,
  reportTabQueuedWork,
} from "@/lib/tab-queued-work"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  __setTabStoreLocalModeForTests,
  resetTabStore,
  useTabStore,
} from "@/stores/tab-store"

import { MobileLayoutProvider, type MobileLayout } from "../mobile-layout"
import {
  MobileNavigatorProvider,
  useMobileNavigator,
} from "../mobile-navigator"
import {
  MOBILE_KEPT_CONVERSATIONS,
  MobileConversationHost,
} from "./mobile-conversation-host"

/** The host as the shell mounts it: fed the navigator's view. */
function Host() {
  const { view } = useMobileNavigator().location
  const shown = view?.v === "conv" || view?.v === "new"
  return <MobileConversationHost view={view} shown={shown} />
}

function renderHost(layout: MobileLayout = "compact") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileLayoutProvider layout={layout}>
        <MobileNavigatorProvider>
          <Host />
        </MobileNavigatorProvider>
      </MobileLayoutProvider>
    </NextIntlClientProvider>
  )
}

function go(search: string) {
  act(() => {
    window.history.replaceState(null, "", `/mobile${search}`)
    window.dispatchEvent(new PopStateEvent("popstate"))
  })
}

const conversations = [5, 6, 7, 8].map((id) => ({
  id,
  folder_id: 1,
  agent_type: "codex",
  title: `Conversation ${id}`,
  status: "pending_review",
  kind: "regular",
}))

beforeEach(() => {
  __setTabStoreLocalModeForTests(true)
  resetTabStore()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: [{ id: 1, name: "repo", path: "/repo" }] as never,
    allFolders: [{ id: 1, name: "repo", path: "/repo" }] as never,
    conversations: conversations as never,
    foldersHydrated: true,
  })
  h.resetConnections()
  __resetTabQueuedWorkForTests()
  h.target.mockReset()
  h.updateStatus.mockReset()
  h.toastError.mockReset()
  h.toastInfo.mockReset()
  h.stopAgent.mockClear()
  h.tree = null
  h.width = 0
  h.terminalOpen = false
  localStorage.removeItem("codeg:mobile-files-pinned")
  window.history.replaceState(null, "", "/mobile?tab=conversations")
})
afterEach(() => {
  __setTabStoreLocalModeForTests(false)
})

const openIds = () =>
  useTabStore
    .getState()
    .tabs.map((tab) => tab.conversationId)
    .sort()

const tabIdOf = (conversationId: number) =>
  useTabStore
    .getState()
    .tabs.find((tab) => tab.conversationId === conversationId)!.id

const flush = () => act(async () => {})

const views = () =>
  screen
    .queryAllByTestId("tab-view")
    .map((el) => [
      el.dataset.conversation,
      el.dataset.active,
      el.dataset.visible,
    ])

describe("MobileConversationHost", () => {
  it("opens the conversation the address names, as the desktop view", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    expect(views()).toEqual([["5", "true", "true"]])
    expect(screen.getByTestId("tab-view").dataset.dir).toBe("/repo")
    expect(screen.getByTestId("read-marker").dataset.conversation).toBe("5")
    expect(screen.getByRole("heading", { name: "Conversation 5" })).toBeTruthy()
  })

  it("opens its terminal in the conversation's directory, a chat's in its own folder", () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 1, name: "repo", path: "/repo", kind: "regular" },
        { id: 9, name: "chat", path: "/chats/9", kind: "chat" },
      ] as never,
      conversations: [
        ...conversations,
        { ...conversations[0], id: 90, folder_id: 9 },
      ] as never,
    })
    renderHost()
    const terminal = () => ({
      ...screen.getByTestId("terminal-button").dataset,
    })
    go("?tab=conversations&v=conv&id=5")
    expect(terminal()).toMatchObject({ dir: "/repo", folder: "1" })
    go("?tab=conversations&v=conv&id=90")
    expect(terminal()).toMatchObject({ dir: "/chats/9", folder: "9" })
    // One just sent from here, still marked a chat's draft.
    go("?tab=conversations&v=new&chat=1")
    const draft = useTabStore
      .getState()
      .tabs.find((tab) => tab.conversationId === null)
    act(() =>
      useTabStore
        .getState()
        .bindConversationTab(draft!.id, 91, "codex", "Sent", undefined, 9)
    )
    expect(useTabStore.getState().tabs).toContainEqual(
      expect.objectContaining({ conversationId: 91, isChat: true })
    )
    expect(terminal()).toMatchObject({ dir: "/chats/9", folder: "9" })
  })

  it("keeps a conversation open, hidden and unseen, behind a tab root", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    go("?tab=conversations")
    expect(views()).toEqual([["5", "true", "false"]])
    expect(screen.queryByTestId("read-marker")).toBeNull()
  })

  it("keeps a conversation on screen but unseen under the terminal's sheet", () => {
    h.terminalOpen = true
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    expect(views()).toEqual([["5", "true", "true"]])
    expect(screen.queryByTestId("read-marker")).toBeNull()
  })

  it("leaves no caret in a conversation out of sight", () => {
    // With one there, iOS scrolls no list on the screens after it.
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    document.getSelection()?.collapse(screen.getByTestId("tab-view"), 0)
    go("?tab=conversations")
    expect(document.getSelection()?.rangeCount).toBe(0)
  })

  it(`keeps the ${MOBILE_KEPT_CONVERSATIONS} most recently shown`, async () => {
    renderHost()
    for (const id of [5, 6, 7, 8]) go(`?tab=conversations&v=conv&id=${id}`)
    await waitFor(() => expect(openIds()).toEqual([6, 7, 8]))
    // Coming back to one still open reuses it.
    go("?tab=conversations&v=conv&id=6")
    expect(useTabStore.getState().tabs).toHaveLength(3)
  })

  it("opens a conversation the list has not loaded", async () => {
    h.target.mockResolvedValue({
      conversation_id: 42,
      folder_id: 1,
      agent_type: "codex",
      title: "A sub-session",
    })
    renderHost()
    go("?tab=conversations&v=conv&id=42")
    await waitFor(() => expect(views()).toEqual([["42", "true", "true"]]))
    expect(h.target).toHaveBeenCalledWith(42)
  })

  it("goes back when the conversation is gone", async () => {
    h.target.mockRejectedValue(new Error("no conversation #42"))
    renderHost()
    go("?tab=conversations&v=conv&id=42")
    await waitFor(() => expect(h.toastError).toHaveBeenCalled())
    expect(window.location.search).toBe("?tab=conversations")
  })

  it("turns a draft into its conversation's address once it is sent", () => {
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    const draft = useTabStore
      .getState()
      .tabs.find((tab) => tab.conversationId === null)
    expect(draft).toBeTruthy()
    expect(views()).toEqual([["draft", "true", "true"]])
    act(() =>
      useTabStore
        .getState()
        .bindConversationTab(draft!.id, 9, "codex", "Sent", undefined, 1)
    )
    expect(window.location.search).toBe("?tab=conversations&v=conv&id=9")
    expect(useTabStore.getState().tabs).toHaveLength(1)
  })

  it("does not close one with a turn running until it ends", async () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    act(() => h.setConnection(tabIdOf(5), { status: "prompting" }))
    for (const id of [6, 7, 8]) go(`?tab=conversations&v=conv&id=${id}`)
    await flush()
    expect(openIds()).toEqual([5, 6, 7, 8])
    act(() => h.setConnection(tabIdOf(5), { status: "connected" }))
    await waitFor(() => expect(openIds()).toEqual([6, 7, 8]))
  })

  it("does not close one with messages queued until they are sent", async () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    act(() => reportTabQueuedWork(tabIdOf(5), 2))
    for (const id of [6, 7, 8]) go(`?tab=conversations&v=conv&id=${id}`)
    await flush()
    expect(openIds()).toEqual([5, 6, 7, 8])
    act(() => reportTabQueuedWork(tabIdOf(5), 0))
    await waitFor(() => expect(openIds()).toEqual([6, 7, 8]))
  })

  it("never closes a draft", async () => {
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    for (const id of [5, 6, 7, 8]) go(`?tab=conversations&v=conv&id=${id}`)
    await flush()
    const tabs = useTabStore.getState().tabs
    expect(tabs.some((tab) => tab.conversationId === null)).toBe(true)
    expect(tabs.filter((tab) => tab.conversationId !== null)).toHaveLength(3)
  })

  it("gives a draft the files button, and its ⋯ only once it is sent", async () => {
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    await flush()
    const C = enMessages.Mobile.conversation
    expect(screen.getByRole("button", { name: C.files })).toBeEnabled()
    expect(screen.getByRole("button", { name: C.more })).toBeDisabled()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    expect(screen.getByRole("button", { name: C.more })).toBeEnabled()
  })

  it("marks its conversation completed from ⋯, and open again", async () => {
    h.updateStatus.mockResolvedValue(undefined)
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    const C = enMessages.Folder.conversationCard
    const choose = async (name: string) => {
      fireEvent.click(
        screen.getByRole("button", {
          name: enMessages.Mobile.conversation.more,
          hidden: true,
        })
      )
      const action = await screen.findByRole("button", { name })
      await act(async () => {
        fireEvent.click(action)
      })
    }
    await choose(C.markCompleted)
    expect(h.updateStatus).toHaveBeenLastCalledWith(5, "completed")
    await choose(C.reopen)
    expect(h.updateStatus).toHaveBeenLastCalledWith(5, "in_progress")
  })

  it("shows nothing of the last one while the next is being found", async () => {
    let resolve!: (value: unknown) => void
    h.target.mockReturnValue(new Promise((r) => (resolve = r)))
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    go("?tab=conversations&v=conv&id=42")
    expect(views()).toEqual([["5", "true", "false"]])
    expect(screen.queryByTestId("read-marker")).toBeNull()
    expect(screen.queryByRole("heading", { name: "Conversation 5" })).toBeNull()
    await act(async () =>
      resolve({
        conversation_id: 42,
        folder_id: 1,
        agent_type: "codex",
        title: "A sub-session",
      })
    )
    expect(screen.getByTestId("read-marker").dataset.conversation).toBe("42")
  })

  it("waits for the folders before opening a draft in one", () => {
    useAppWorkspaceStore.setState({ foldersHydrated: false, allFolders: [] })
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    expect(useTabStore.getState().tabs).toHaveLength(0)
    expect(h.toastError).not.toHaveBeenCalled()
    act(() =>
      useAppWorkspaceStore.setState({
        foldersHydrated: true,
        allFolders: [{ id: 1, name: "repo", path: "/repo" }] as never,
      })
    )
    expect(views()).toEqual([["draft", "true", "true"]])
  })

  it("opens a draft only once another's first send is settled", async () => {
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    const first = useTabStore.getState().tabs[0]!.id
    act(() =>
      h.setConnection(first, { status: "connecting", selectorsLocked: true })
    )
    go("?tab=conversations")
    go("?tab=conversations&v=new&folderId=1")
    await flush()
    expect(useTabStore.getState().tabs).toHaveLength(1)
    // Not the sending one in its place: its composer is not this visit's.
    expect(views()).toEqual([["draft", "true", "false"]])
    // It became its conversation; the new draft is a tab of its own.
    act(() => {
      useTabStore
        .getState()
        .bindConversationTab(first, 9, "codex", "Sent", undefined, 1)
      h.setConnection(first, { status: "prompting" })
    })
    await waitFor(() => expect(useTabStore.getState().tabs).toHaveLength(2))
    expect(window.location.search).toBe("?tab=conversations&v=new&folderId=1")
    expect(views()).toContainEqual(["draft", "true", "true"])
  })

  it("leaves the address alone for a draft sent after its screen is left", () => {
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    const draft = useTabStore.getState().tabs[0]!.id
    go("?tab=conversations")
    act(() =>
      useTabStore
        .getState()
        .bindConversationTab(draft, 9, "codex", "Sent", undefined, 1)
    )
    expect(window.location.search).toBe("?tab=conversations")
  })

  it("keeps showing its draft when the composer moves it to another folder", async () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        { id: 1, name: "repo", path: "/repo" },
        { id: 2, name: "other", path: "/other" },
      ] as never,
    })
    renderHost()
    go("?tab=conversations&v=new&folderId=1")
    const draft = useTabStore.getState().tabs[0]!.id
    act(() => {
      useTabStore
        .getState()
        .openNewConversationTab(2, "/other", { retargetTabId: draft })
      useTabStore.getState().consumeDraftRetargets()
    })
    await waitFor(() =>
      expect(useTabStore.getState().tabs[0]).toMatchObject({
        id: draft,
        folderId: 2,
      })
    )
    expect(views()).toEqual([["draft", "true", "true"]])
  })

  it("follows a conversation replaced by a new session to that draft", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    act(() => {
      // The load-error banner's "new session".
      const st = useTabStore.getState()
      st.openNewConversationTab(1, "/repo", { inheritFromActive: true })
      st.closeTab(tabIdOf(5))
    })
    expect(window.location.search).toBe("?tab=conversations&v=new&folderId=1")
    expect(useTabStore.getState().tabs).toHaveLength(1)
    expect(views()).toEqual([["draft", "true", "true"]])
  })

  it("goes back when a conversation on screen is closed with no draft to show", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    go("?tab=conversations&v=conv&id=6")
    act(() => {
      useTabStore.getState().closeTab(tabIdOf(6), { recordForReopen: false })
    })
    expect(window.location.search).not.toContain("id=6")
  })
})

describe("MobileConversationHost, a conversation deleted on screen", () => {
  it("goes back rather than taking the active draft as its stand-in", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=7")
    act(() => {
      const st = useTabStore.getState()
      // A draft left open, active once the deleted conversation's tab goes.
      st.openNewConversationTab(1, "/repo")
      st.switchTab(tabIdOf(7))
    })
    act(() => {
      useAppWorkspaceStore.getState().applyConversationRemove(7)
      useTabStore.getState().closeTab(tabIdOf(7), { recordForReopen: false })
    })
    expect(window.location.search).toBe("?tab=conversations")
  })

  it("goes back when another client deletes it and its tab stays", () => {
    renderHost()
    go("?tab=conversations&v=conv&id=8")
    act(() => useAppWorkspaceStore.getState().applyConversationRemove(8))
    expect(openIds()).toEqual([8])
    expect(window.location.search).toBe("?tab=conversations")
  })
})

describe("MobileConversationHost, files & changes on a wide screen", () => {
  const filesButton = () =>
    screen.getByRole("button", { name: enMessages.Mobile.conversation.files })

  it("pins it beside a conversation with the room, without hiding it", async () => {
    h.width = 1000
    renderHost("split")
    go("?tab=conversations&v=conv&id=5")
    await flush()
    expect(screen.getByTestId("files-column")).toBeTruthy()
    expect(filesButton().getAttribute("aria-pressed")).toBe("true")
    // The conversation is still seen beside it.
    expect(screen.getByTestId("read-marker").dataset.conversation).toBe("5")
    // Kept across conversations.
    go("?tab=conversations&v=conv&id=6")
    expect(screen.getByTestId("files-column")).toBeTruthy()
  })

  it("unpins it from its button or its ✕, remembered", async () => {
    h.width = 1000
    renderHost("split")
    go("?tab=conversations&v=conv&id=5")
    await flush()
    act(() => filesButton().click())
    expect(screen.queryByTestId("files-column")).toBeNull()
    expect(localStorage.getItem("codeg:mobile-files-pinned")).toBe("0")
    // Unpinned, the button pins it again — no drawer.
    act(() => filesButton().click())
    expect(screen.getByTestId("files-column")).toBeTruthy()
    expect(screen.queryByTestId("files-drawer")).toBeNull()
    act(() => screen.getByRole("button", { name: "unpin" }).click())
    expect(screen.queryByTestId("files-column")).toBeNull()
  })

  it("is a drawer over the conversation without the room", async () => {
    h.width = 700
    renderHost("split")
    go("?tab=conversations&v=conv&id=5")
    await flush()
    expect(screen.queryByTestId("files-column")).toBeNull()
    act(() => filesButton().click())
    expect(screen.getByTestId("files-drawer")).toBeTruthy()
    expect(screen.queryByTestId("read-marker")).toBeNull()
  })

  it("is never pinned on a phone", async () => {
    h.width = 1000
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    expect(screen.queryByTestId("files-column")).toBeNull()
    expect(filesButton().getAttribute("aria-pressed")).toBeNull()
  })
})

describe("the agents a conversation started", () => {
  const openMenu = () =>
    act(() => screen.getByRole("button", { name: "More actions" }).click())

  it("are in its menu: a tap opens one's conversation, over this one", async () => {
    h.tree = collabTreeFixture([
      collabAgentFixture({ conversation_id: 6, parent_id: 5, title: "tests" }),
      // Another agent's own: its conversation lists it.
      collabAgentFixture({ conversation_id: 7, parent_id: 6, title: "deeper" }),
    ])
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    openMenu()
    fireEvent.click(
      await screen.findByRole("button", { name: "Sub-conversations (1)" })
    )

    const row = await screen.findByTestId("collab-agent-row")
    expect(row).toHaveTextContent("tests")
    fireEvent.click(screen.getByRole("button", { name: "Stop tests" }))
    expect(h.stopAgent).toHaveBeenCalledExactlyOnceWith(6)

    fireEvent.click(screen.getByText("tests"))
    await waitFor(() =>
      expect(new URLSearchParams(window.location.search).get("id")).toBe("6")
    )
  })

  it("are not offered where there are none", async () => {
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    openMenu()
    await screen.findByRole("button", { name: "Rename" })
    expect(
      screen.queryByRole("button", { name: /Sub-conversations/ })
    ).toBeNull()
  })

  it("leave a worktree with changes behind, and the screen says where", async () => {
    h.deleteConversation.mockResolvedValueOnce("/repo-tests")
    renderHost()
    go("?tab=conversations&v=conv&id=5")
    await flush()
    openMenu()
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }))
    const dialog = await screen.findByRole("alertdialog")
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }))
    await waitFor(() =>
      expect(h.toastInfo).toHaveBeenCalledExactlyOnceWith(
        "A worktree was kept because it has changes",
        expect.objectContaining({ description: "/repo-tests" })
      )
    )
  })
})
