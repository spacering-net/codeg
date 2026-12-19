import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ toastError: vi.fn(), viewerOpen: false }))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
// The conversations list's own tests cover its sync; here it would only reach a backend.
vi.mock("./conversations/inbox-sync", () => ({ InboxSync: () => null }))
// The screens' own tests cover them; here only where the shell puts them.
vi.mock("./conversation/mobile-conversation-host", () => ({
  MobileConversationHost: ({ shown }: { shown: boolean }) => (
    <div data-testid="conversation-host" data-shown={String(shown)} />
  ),
}))
vi.mock("./conversation/mobile-file-viewer", () => ({
  MobileFileViewer: () => null,
  useMobileFileViewerOpen: (enabled: boolean) => enabled && h.viewerOpen,
}))
vi.mock("@/contexts/personal-agent-context", () => ({
  usePrimaryAgent: () => ({ needsOwner: false, snapshot: null }),
}))
vi.mock("@/components/personal-agent/use-assistants-badge", () => ({
  useAssistantsBadge: () => ({ unreadBots: 2, needsOwner: false }),
}))
vi.mock("./workbench/mobile-assistant-chat-screen", () => ({
  MobileAssistantChatScreen: () => <h1>assistant-chat-screen</h1>,
}))
vi.mock("./workbench/mobile-assistant-screen", () => ({
  MobileAssistantScreen: () => <h1>assistant-screen</h1>,
}))
vi.mock("./settings/mobile-settings-screen", () => ({
  MobileSettingsScreen: () => <h1>Navigation</h1>,
}))
vi.mock("./workbench/mobile-tasks-screen", () => ({
  MobileTasksScreen: () => <h1>tasks-screen</h1>,
}))
vi.mock("./workbench/mobile-workbench-screen", () => ({
  MobileWorkbenchScreen: () => <h1>workbench-screen</h1>,
}))

import enMessages from "@/i18n/messages/en.json"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { MobileShell } from "./mobile-shell"

const M = enMessages.Mobile
const address = () => `${window.location.pathname}${window.location.search}`

function renderShell() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileShell />
    </NextIntlClientProvider>
  )
}

function hydrate(conversationIds: number[]) {
  act(() => {
    useAppWorkspaceStore.setState({
      foldersHydrated: true,
      conversationsLoading: false,
      folders: [{ id: 7 }] as never,
      conversations: conversationIds.map((id) => ({
        id,
        folder_id: 7,
      })) as never,
    })
  })
}

beforeEach(() => {
  h.toastError.mockReset()
  h.viewerOpen = false
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    foldersHydrated: false,
    conversationsLoading: true,
  })
  window.history.replaceState(null, "", "/mobile")
})
afterEach(() => {
  document.documentElement.style.removeProperty("--kb-inset")
})

describe("MobileShell", () => {
  it("opens on the conversations and switches tabs in place", () => {
    renderShell()
    // The assistants' badge: how many have something unread.
    expect(
      screen.getByRole("button", { name: new RegExp(M.tabs.assistant) })
        .textContent
    ).toContain("2")
    expect(
      screen.getByRole("button", {
        name: M.tabs.conversations,
        current: "page",
      })
    ).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: M.tabs.settings }))
    expect(address()).toBe("/mobile?tab=settings")
    expect(screen.getByRole("heading", { name: M.tabs.settings })).toBeVisible()
    // The conversations stay mounted, hidden.
    expect(
      screen.getByRole("heading", { name: M.tabs.conversations, hidden: true })
    ).not.toBeVisible()
  })

  it("opens a workspace deep link as the conversation screen", async () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?folderId=7&conversationId=42&agent=codex"
    )
    renderShell()
    hydrate([42])
    await waitFor(() =>
      expect(address()).toBe("/mobile?tab=conversations&v=conv&id=42")
    )
    // The conversation layer on screen, no tab bar.
    expect(screen.queryByRole("navigation", { name: M.tabBar })).toBeNull()
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
  })

  it("does not show a conversation a file viewer covers", () => {
    h.viewerOpen = true
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&v=conv&id=42"
    )
    renderShell()
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("false")
  })

  it("keeps a deep link through a tab switch made before the lists are in", async () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?folderId=7&conversationId=42"
    )
    renderShell()
    fireEvent.click(screen.getByRole("button", { name: M.tabs.tasks }))
    expect(address()).toBe("/mobile?tab=tasks")
    hydrate([42])
    await waitFor(() =>
      expect(address()).toBe("/mobile?tab=tasks&v=conv&id=42")
    )
  })

  it("opens a draft above the tab shown, which stays selected under it", () => {
    useAppWorkspaceStore.setState({
      allFolders: [{ id: 7, kind: "regular" }] as never,
      activeFolderId: 7,
    })
    window.history.replaceState(null, "", "/mobile?tab=tasks")
    renderShell()
    fireEvent.click(screen.getByRole("button", { name: M.newConversation }))
    expect(address()).toBe("/mobile?tab=tasks&v=new&folderId=7")
    expect(screen.queryByRole("navigation", { name: M.tabBar })).toBeNull()
    act(() => window.history.back())
  })

  it("says so when the linked conversation is gone", async () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?folderId=7&conversationId=42"
    )
    renderShell()
    hydrate([1])
    await waitFor(() => expect(h.toastError).toHaveBeenCalled())
    expect(address()).toBe("/mobile?tab=conversations")
  })

  it("keeps --kb-inset on the root", () => {
    renderShell()
    expect(document.documentElement.style.getPropertyValue("--kb-inset")).toBe(
      "0px"
    )
  })
})
