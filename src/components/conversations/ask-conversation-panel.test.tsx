import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useContext } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  AuxPanelProvider,
  useAuxPanelContext,
} from "@/contexts/aux-panel-context"
import { useTabStore } from "@/contexts/tab-context"
import enMessages from "@/i18n/messages/en.json"
import type { CollabTree } from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import {
  clearMessageInputDraftV2,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"
import {
  selectedAsk,
  useAskConversationStore,
} from "@/stores/ask-conversation-store"
import { AskConversationDock, PhoneAskDock } from "./ask-conversation-panel"
import {
  AskPanelContext,
  AskPanelSlot,
  OpenNavSubAgentContext,
  StackedAskPanel,
  resolveAskColumns,
} from "./ask-panel-slot"

const given = vi.hoisted(() => ({
  narrow: false,
  childConnectionId: "connection-9",
  activateConversationPane: vi.fn(),
  openAgentTab: vi.fn(),
  connections: {
    getActiveKey: vi.fn(),
    getConnection: () => ({ status: "connected" }),
    subscribeKey: () => () => {},
  },
  actions: { registerLiveSurfaceKeys: vi.fn(), setActiveKey: vi.fn() },
}))
vi.mock("@/contexts/tab-context", async () => {
  const { create } = await import("zustand")
  const useTabStore = create<{ activeTabId: string }>((set) => ({
    tabs: [
      { id: "one", conversationId: 1 },
      { id: "two", conversationId: 2 },
    ],
    activeTabId: "one",
    switchTab: (id: string) => set({ activeTabId: id }),
  }))
  return { useTabStore }
})
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({ isConversations: true }),
}))
vi.mock("@/contexts/workspace-context", () => ({
  useOptionalWorkspaceActions: () => ({
    activateConversationPane: given.activateConversationPane,
  }),
}))
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolderId: 10 }),
}))
vi.mock("@/contexts/acp-connections-context", () => ({
  useAcpActions: () => given.actions,
  useConnectionStore: () => given.connections,
}))
vi.mock("@/hooks/use-platform", () => ({ detectPlatform: () => "macos" }))
vi.mock("@/lib/platform", () => ({
  isDesktop: () => false,
  subscribe: async () => () => {},
}))
vi.mock("@/lib/api", () => ({ createAskConversation: vi.fn() }))
vi.mock("@/hooks/use-open-agent-tab", () => ({
  useOpenAgentTab: () => given.openAgentTab,
}))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => given.narrow }))
vi.mock("@/hooks/use-ask-conversations", () => ({
  useLinkedConversations: () => [],
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: () => undefined,
}))
vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))
vi.mock("@/hooks/use-delegation-card-model", () => ({
  useDelegationCardModel: ({
    parentToolUseId,
  }: {
    parentToolUseId: string
  }) => ({
    identity: { agentType: "codex", assistantId: null },
    childConversationId: parentToolUseId === "tool-1" ? 10 : null,
  }),
}))
vi.mock("@/hooks/use-collab-tree", () => ({
  useCollabSelect: <T,>(_id: number, select: (tree: CollabTree) => T): T =>
    select(
      collabTreeFixture([
        collabAgentFixture({
          conversation_id: 9,
          title: "build",
          connection_id: given.childConnectionId,
        }),
      ])
    ),
}))
vi.mock("@/components/message/live-transcript-view", () => ({
  LiveTranscriptView: ({
    conversationId,
    connectionId,
  }: {
    conversationId: number
    connectionId: string | null
  }) => (
    <div data-child={conversationId} data-connection={connectionId}>
      Child transcript
    </div>
  ),
}))
vi.mock("@/components/canvas/canvas-conversation-surface", () => ({
  draftRuntimeConversationId: () => -111,
  CanvasConversationSurface: ({
    contextKey,
    draftStorageKey,
    isActive,
    takesJumps,
    connectInBackground,
  }: {
    contextKey: string
    draftStorageKey: string
    isActive: boolean
    takesJumps: boolean
    connectInBackground: boolean
  }) => (
    <input
      aria-label="question"
      data-session={contextKey}
      data-storage={draftStorageKey}
      data-active={isActive}
      data-takes-jumps={takesJumps}
      data-background={connectInBackground}
    />
  ),
}))

const t = enMessages.Folder
const ask = useAskConversationStore.getState
const source = {
  parentConversationId: 1,
  folderId: 10,
  workingDir: "/work",
  agentType: "codex" as const,
}
function existing(
  parentConversationId = 1,
  conversationId = parentConversationId + 10
) {
  act(() => {
    ask().openExisting({
      ...source,
      parentConversationId,
      conversationId,
      kind: "ask",
    })
  })
}

function NavRow() {
  const open = useContext(OpenNavSubAgentContext)
  return (
    <>
      <button onClick={() => open?.({ kind: "collab", conversationId: 9 })}>
        Child row
      </button>
      <button
        onClick={() =>
          open?.({ kind: "delegation", source: { parentToolUseId: "tool-1" } })
        }
      >
        Old child row
      </button>
    </>
  )
}

function Workspace() {
  const { isOpen, activeTab, openTab, toggle } = useAuxPanelContext()
  const open = useContext(AskPanelContext) != null
  const main = (
    <main>
      <input aria-label="original" />
      <button onClick={() => openTab("session_details")}>Details</button>
      <button onClick={() => openTab("file_tree")}>Files</button>
      <button onClick={toggle}>Toggle panel</button>
    </main>
  )
  return given.narrow ? (
    <StackedAskPanel open={open}>{main}</StackedAskPanel>
  ) : (
    <>
      {main}
      {isOpen && activeTab === "session_details" && (
        <aside>
          {open ? (
            <AskPanelSlot />
          ) : (
            <>
              <button onClick={() => existing()}>Question row</button>
              <NavRow />
            </>
          )}
        </aside>
      )}
    </>
  )
}
function workspace() {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AuxPanelProvider>
        <AskConversationDock>
          <Workspace />
        </AskConversationDock>
      </AuxPanelProvider>
    </NextIntlClientProvider>
  )
}
function click(name: string) {
  fireEvent.click(screen.getByRole("button", { name }))
}
beforeEach(() => {
  localStorage.clear()
  vi.clearAllMocks()
  given.narrow = false
  given.childConnectionId = "connection-9"
  given.connections.getActiveKey.mockReturnValue(null)
  ask().reset()
  useTabStore.setState({ activeTabId: "one" })
})

describe("space for two conversations", () => {
  const desktop = {
    width: 976,
    sidebarMin: 224,
    gap: 6,
    zoom: 100,
    auxMin: 200,
    auxMax: 900,
    centerMin: 420,
  }

  it("reserves the sidebar and each gap before choosing a second row", () => {
    expect(resolveAskColumns(desktop)).toEqual({ main: 420, ask: 320 })
    expect(resolveAskColumns({ ...desktop, width: 975 })).toBeNull()
    // A closed sidebar also gives back its gap.
    expect(
      resolveAskColumns({ ...desktop, width: 746, sidebarMin: 0 })
    ).toEqual({ main: 420, ask: 320 })
    // Native macOS traffic lights need more room.
    expect(resolveAskColumns({ ...desktop, sidebarMin: 300 })).toBeNull()
  })

  it("protects both editors at larger zoom and honours the native rail limits", () => {
    const wide = { ...desktop, width: 1600 }
    expect(resolveAskColumns({ ...wide, auxMin: 340 })?.ask).toBe(340)
    expect(resolveAskColumns({ ...wide, zoom: 125 })).toEqual({
      main: 420,
      ask: 400,
    })
    expect(resolveAskColumns({ ...wide, zoom: 150 })).toEqual({
      main: 480,
      ask: 480,
    })
    expect(resolveAskColumns({ ...wide, zoom: 300, width: 3000 })).toBeNull()
  })
})

describe("linked conversation layout", () => {
  it("docks the live child across layouts without creating an ask or changing tabs", () => {
    const view = render(workspace())
    click("Details")
    click("Child row")
    const child = screen.getByText("Child transcript")
    expect(given.activateConversationPane).toHaveBeenCalledOnce()
    expect(child.closest("aside")).toBeInTheDocument()
    expect(child).toHaveAttribute("data-child", "9")
    expect(child).toHaveAttribute("data-connection", "connection-9")
    expect(screen.getByRole("heading", { name: /build/ })).toBeInTheDocument()
    click(enMessages.PersonalAgent.timeline.openConversation)
    expect(given.openAgentTab).toHaveBeenCalledExactlyOnceWith(9)
    expect(screen.queryByLabelText("question")).toBeNull()
    expect(screen.queryByTitle(t.askConversations.convertToRegular)).toBeNull()
    expect(screen.queryByRole("dialog")).toBeNull()
    expect(ask().targets).toEqual({})
    expect(useTabStore.getState().activeTabId).toBe("one")

    given.narrow = true
    given.childConnectionId = "reconnected"
    view.rerender(workspace())
    expect(screen.getByRole("separator")).toBeInTheDocument()
    expect(screen.getByText("Child transcript")).toBe(child)
    const stack = child.closest(".stacked-ask")
    expect(stack).toContainElement(screen.getByLabelText("original"))
    expect(child).toHaveAttribute("data-connection", "reconnected")
    click(t.askConversations.collapse)
    expect(child).not.toBeInTheDocument()
    expect(screen.getByLabelText("original").closest(".stacked-ask")).toBeNull()
    expect(screen.queryByRole("separator")).toBeNull()
  })

  it("shows a sub-agent of a conversation from before agents had names", () => {
    render(workspace())
    click("Details")
    click("Old child row")
    const child = screen.getByText("Child transcript")
    expect(child).toHaveAttribute("data-child", "10")
    expect(child).not.toHaveAttribute("data-connection")
    expect(
      screen.queryByTitle(enMessages.PersonalAgent.timeline.openConversation)
    ).toBeNull()
  })

  it("returns to the navigator and preserves the draft without following the child to another tab", () => {
    render(workspace())
    existing()
    const editor = screen.getByLabelText("question")
    fireEvent.change(editor, { target: { value: "unsent" } })
    click(t.sessionDetails.menuLabel)
    click("Child row")
    expect(editor.closest("section")).toHaveAttribute("inert")
    click(t.sessionDetails.menuLabel)
    expect(screen.queryByText("Child transcript")).toBeNull()
    click("Question row")
    expect(screen.getByLabelText("question")).toBe(editor)
    expect(editor).toHaveValue("unsent")
    click(t.sessionDetails.menuLabel)
    click("Child row")
    act(() => useTabStore.getState().switchTab("two"))
    expect(screen.queryByText("Child transcript")).toBeNull()
    expect(screen.getByText("Child row")).toBeInTheDocument()
  })

  it("keeps the same editor through back, repeat click, collapse and a change of layout", () => {
    const view = render(workspace())
    const original = screen.getByLabelText("original")
    expect(screen.queryByTitle(t.askConversations.title)).toBeNull()
    existing()
    const editor = screen.getByLabelText("question")
    expect(editor.closest("aside")).toBeInTheDocument()
    const container = editor.closest("section")!.parentElement!
    expect(screen.queryByRole("dialog")).toBeNull()
    fireEvent.change(editor, { target: { value: "unsent text" } })
    click(t.sessionDetails.menuLabel)
    expect(editor).not.toBeInTheDocument()
    expect(container.parentElement).toBeNull()
    existing()
    expect(screen.getByLabelText("question")).toBe(editor)
    // In the right column only the title bar's toggle closes the panel.
    expect(
      screen.getByRole("button", { name: t.askConversations.collapse })
    ).toHaveClass("hidden", "[.stacked-ask_&]:inline-flex")
    click("Toggle panel")
    expect(screen.getByLabelText("original")).toBe(original)
    expect(editor).not.toBeInTheDocument()
    click("Details")
    click("Question row")
    given.narrow = true
    view.rerender(workspace())
    expect(
      screen.getByRole("separator", { name: t.askConversations.resize })
    ).toBeInTheDocument()
    expect(editor.closest('[data-panel-id="ask-linked"]')).toBeInTheDocument()
    expect(screen.getByLabelText("question")).toBe(editor)
    expect(editor).toHaveValue("unsent text")
    const main = screen.getByLabelText("original")
    click(t.askConversations.collapse)
    expect(screen.queryByRole("separator")).toBeNull()
    expect(screen.getByLabelText("original")).toBe(main)
  })

  it("returns to the existing list when leaving Session Details, with no extra entry", () => {
    render(workspace())
    click("Details")
    click("Question row")
    const editor = screen.getByLabelText("question")
    expect(
      screen.queryByRole("button", { name: t.askConversations.title })
    ).toBeNull()
    fireEvent.change(editor, { target: { value: "second question" } })
    click("Files")
    expect(editor).not.toBeInTheDocument()
    click("Details")
    expect(editor).not.toBeInTheDocument()
    click("Question row")
    expect(screen.getByLabelText("question")).toBe(editor)
    expect(editor).toHaveValue("second question")
    click(t.sessionDetails.menuLabel)
    expect(screen.getByRole("button", { name: "Question row" })).toBeVisible()
  })

  it("follows the source tab, isolates other tabs and removes a deleted row", () => {
    render(workspace())
    existing()
    const editor = screen.getByLabelText("question")
    existing(2)
    expect(useTabStore.getState().activeTabId).toBe("two")
    expect(editor.closest("section")).toHaveAttribute("inert")
    const other = screen.getByLabelText("question", {
      selector: '[data-active="true"]',
    })
    expect(other).not.toBe(editor)
    expect(other).toHaveAttribute(
      "data-session",
      selectedAsk(ask(), 2)!.contextKey
    )
    act(() => useTabStore.setState({ activeTabId: "one" }))
    expect(other.closest("section")).toHaveAttribute("inert")
    expect(editor).toHaveAttribute("data-active", "true")
    act(() => ask().removeConversation(11))
    expect(screen.queryByLabelText("question")).toBeNull()
    expect(screen.queryByTitle(t.askConversations.title)).toBeNull()
  })

  it("accepts a search jump when the result opens the source tab too", () => {
    const tabs = useTabStore.getState().tabs
    render(workspace())
    existing()
    const first = screen.getByLabelText("question")
    click(t.sessionDetails.menuLabel)
    act(() => useTabStore.setState({ tabs: tabs.slice(0, 1) }))
    act(() => {
      // Search checks that the ask can open before bringing its parent up.
      ask().openExisting({
        ...source,
        parentConversationId: 2,
        conversationId: 12,
        kind: "ask",
      })
      useTabStore.setState({ tabs, activeTabId: "two" })
    })
    expect(first).toHaveAttribute("data-takes-jumps", "false")
    expect(
      screen.getByLabelText("question", {
        selector: '[data-takes-jumps="true"]',
      })
    ).toHaveAttribute("data-session", selectedAsk(ask(), 2)!.contextKey)
  })

  it("releases the kept editor when its source tab closes", () => {
    render(workspace())
    existing()
    const editor = screen.getByLabelText("question")
    existing(2)
    act(() =>
      useTabStore.setState({ rawTabs: useTabStore.getState().tabs.slice(1) })
    )
    expect(editor).not.toBeInTheDocument()
    expect(selectedAsk(ask(), 1)).toBeNull()
    expect(Object.values(ask().targets).map((t) => t.conversationId)).toEqual([
      12,
    ])
  })

  it("keeps a queued send live but leaves focus with the main tab when collapsed", () => {
    render(workspace())
    act(() => {
      ask().openNew({
        ...source,
        initialSend: {
          draft: {
            blocks: [{ type: "text", text: "why" }],
            displayText: "why",
          },
          modeId: null,
        },
      })
    })
    const key = selectedAsk(ask(), 1)!.contextKey
    const editor = screen.getByLabelText("question")
    given.connections.getActiveKey.mockReturnValue(key)
    click("Toggle panel")
    expect(editor).toHaveAttribute("data-active", "false")
    expect(editor).toHaveAttribute("data-background", "true")
    expect(given.actions.setActiveKey).toHaveBeenCalledWith("one")
    expect(given.actions.registerLiveSurfaceKeys).toHaveBeenLastCalledWith(
      `ask-panel:${key}`,
      new Set([key])
    )
    act(() => {
      ask().setCreating(key, true)
      ask().consumeInitialSend(key)
      ask().setCreated(key, 123, 1, -111)
      ask().setCreating(key, false)
    })
    expect(screen.queryByLabelText("question")).toBeNull()
    existing(1, 123)
    expect(screen.getByLabelText("question")).toBe(editor)
  })

  it("saves the follow-up under the row's permanent key without restarting the first turn", () => {
    render(workspace())
    act(() => {
      ask().openNew({
        ...source,
        initialSend: {
          draft: {
            blocks: [{ type: "text", text: "why?" }],
            displayText: "why?",
          },
          modeId: null,
        },
      })
    })
    const session = selectedAsk(ask(), 1)!.contextKey
    const editor = screen.getByLabelText("question")
    const draftKey = editor.getAttribute("data-storage")!
    const doc = {
      type: "doc",
      content: [
        {
          type: "paragraph",
          content: [{ type: "text", text: "next question" }],
        },
      ],
    }
    saveMessageInputDraftV2(draftKey, doc)
    act(() => {
      ask().consumeInitialSend(session)
      ask().setCreated(session, 11, 1, -111)
    })
    expect(editor).toHaveAttribute("data-session", session)
    expect(loadMessageInputDraftV2(draftKey)).toBeNull()
    act(() => {
      ask().openExisting({ ...source, conversationId: 12, kind: "ask" })
    })
    existing()
    const savedKey = screen
      .getByLabelText("question")
      .getAttribute("data-storage")!
    expect(savedKey).toBe("canvas-draft:ask-drawer-11")
    expect(loadMessageInputDraftV2(savedKey)).toEqual({ kind: "doc", doc })
    clearMessageInputDraftV2(savedKey)
  })

  it("closes the phone's files sheet and opens an inline row only for its current conversation", () => {
    const hideSheet = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PhoneAskDock parentId={1} onReveal={hideSheet}>
          <StackedAskPanel open>
            <input aria-label="original" />
          </StackedAskPanel>
          <NavRow />
        </PhoneAskDock>
      </NextIntlClientProvider>
    )
    const main = screen.getByLabelText("original")
    existing(2)
    expect(hideSheet).not.toHaveBeenCalled()
    click("Child row")
    expect(hideSheet).toHaveBeenCalledOnce()
    expect(screen.getByText("Child transcript")).toBeVisible()
    expect(screen.getByRole("separator")).toBeInTheDocument()
    existing()
    expect(hideSheet).toHaveBeenCalledTimes(2)
    expect(screen.queryByText("Child transcript")).toBeNull()
    expect(screen.getByRole("separator")).toBeInTheDocument()
    expect(screen.getByLabelText("original")).toBe(main)
    expect(
      screen.queryByRole("button", { name: t.askConversations.title })
    ).toBeNull()
    click(t.askConversations.collapse)
    expect(screen.queryByLabelText("question")).toBeNull()
    expect(main).toBeInTheDocument()
    existing()
    const active = screen.getByLabelText("question", {
      selector: '[data-active="true"]',
    })
    expect(active).toHaveAttribute(
      "data-session",
      selectedAsk(ask(), 1)!.contextKey
    )
    expect(active).toBeVisible()
    expect(
      screen
        .getByLabelText("question", {
          selector: '[data-active="false"]',
        })
        .closest("section")
    ).toHaveAttribute("inert")
  })
})
