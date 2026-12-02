import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import { useTabStore } from "@/stores/tab-store"
import { useAskConversationDrawerStore } from "@/stores/ask-conversation-drawer-store"
import en from "@/i18n/messages/en.json"
import { AskRecallButton } from "./ask-recall-button"
const h = vi.hoisted(() => ({
  isOpen: false,
  activeTab: "file_tree",
  openTab: vi.fn(),
  setOpen: vi.fn(),
  rows: [
    {
      id: 9,
      title: "Why?",
      agent_type: "codex",
      status: "in_progress",
      folder_id: 3,
    },
  ],
}))
vi.mock("@/contexts/aux-panel-context", () => ({ useAuxPanelContext: () => h }))
vi.mock("@/hooks/use-ask-conversations", () => ({
  useAskConversations: () => h.rows,
}))
beforeEach(() => {
  h.isOpen = false
  h.activeTab = "file_tree"
  vi.clearAllMocks()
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
it("does not show recall for an unpersisted main conversation", () => {
  render(
    <NextIntlClientProvider locale="en" messages={en}>
      <AskRecallButton conversationId={null} />
    </NextIntlClientProvider>
  )
  expect(screen.queryByRole("button")).not.toBeInTheDocument()
})
