import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore } from "@/stores/tab-store"
import { useAskConversationDrawerStore } from "@/stores/ask-conversation-drawer-store"
import en from "@/i18n/messages/en.json"
import { AskRecallButton } from "./ask-recall-button"

const h = vi.hoisted(() => ({
  isOpen: false,
  activeTab: "file_tree",
  openTab: vi.fn(),
  setOpen: vi.fn(),
  asks: [
    {
      id: 9,
      title: "Why?",
      kind: "ask",
      agent_type: "codex",
      status: "in_progress",
      folder_id: 3,
      created_at: "2026-12-01T10:00:00.000Z",
    },
  ],
  checks: [] as {
    id: number
    title: string
    kind: string
    agent_type: string
    status: string
    folder_id: number
    created_at: string
  }[],
}))
vi.mock("@/contexts/aux-panel-context", () => ({ useAuxPanelContext: () => h }))
vi.mock("@/hooks/use-ask-conversations", () => ({
  useAskConversations: () => h.asks,
  useCheckConversations: () => h.checks,
}))
beforeEach(() => {
  h.isOpen = false
  h.activeTab = "file_tree"
  h.asks = [
    {
      id: 9,
      title: "Why?",
      kind: "ask",
      agent_type: "codex",
      status: "in_progress",
      folder_id: 3,
      created_at: "2026-12-01T10:00:00.000Z",
    },
  ]
  h.checks = []
  vi.clearAllMocks()
  useAppWorkspaceStore.setState({ allFolders: [] })
  useAskConversationDrawerStore.setState({
    target: null,
    targets: {},
    activeByParent: {},
    discardArmed: false,
  })
  useTabStore.setState({
    activeTabId: "parent",
    tabs: [
      {
        id: "parent",
        kind: "conversation",
        conversationId: 1,
        folderId: 3,
        agentType: "codex",
        title: "Main",
        isPinned: false,
      },
    ],
  })
})
it("recalls the newest question with count and running indicator, then collapses the same parent's panel", () => {
  const { rerender } = render(
    <NextIntlClientProvider locale="en" messages={en}>
      <AskRecallButton conversationId={1} />
    </NextIntlClientProvider>
  )
  const button = screen.getByRole("button", { name: "Questions (1)" })
  expect(button.querySelector(".motion-safe\\:animate-pulse")).not.toBeNull()
  fireEvent.click(button)
  expect(h.openTab).toHaveBeenCalledWith("ask")
  expect(
    useAskConversationDrawerStore.getState().activeByParent[1]?.conversationId
  ).toBe(9)
  h.isOpen = true
  h.activeTab = "ask"
  rerender(
    <NextIntlClientProvider locale="en" messages={en}>
      <AskRecallButton conversationId={1} />
    </NextIntlClientProvider>
  )
  fireEvent.click(button)
  expect(h.setOpen).toHaveBeenCalledWith(false)
})

it("counts check conversations and resolves workingDir from loaded folders", () => {
  useAppWorkspaceStore.setState({
    allFolders: [
      {
        id: 5,
        name: "wt",
        path: "/repo-wt",
        git_branch: null,
        parent_id: 3,
        is_open: true,
        kind: "regular",
        last_opened_at: "",
        opened_conversation_ids: [],
      },
    ],
  })
  h.asks = []
  h.checks = [
    {
      id: 19,
      title: "Check",
      kind: "check",
      agent_type: "codex",
      status: "completed",
      folder_id: 5,
      created_at: "2026-12-01T11:00:00.000Z",
    },
  ]
  render(
    <NextIntlClientProvider locale="en" messages={en}>
      <AskRecallButton conversationId={1} />
    </NextIntlClientProvider>
  )
  const button = screen.getByRole("button", { name: "Questions (1)" })
  fireEvent.click(button)
  expect(
    useAskConversationDrawerStore.getState().activeByParent[1]
  ).toMatchObject({
    kind: "check",
    conversationId: 19,
    workingDir: "/repo-wt",
  })
})

it("does not show recall for an unpersisted main conversation", () => {
  render(
    <NextIntlClientProvider locale="en" messages={en}>
      <AskRecallButton conversationId={null} />
    </NextIntlClientProvider>
  )
  expect(screen.queryByRole("button")).not.toBeInTheDocument()
})
