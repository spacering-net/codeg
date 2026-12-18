import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ toastError: vi.fn(), viewerOpen: false }))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
// The inbox's own tests cover its sync; here it would only reach a backend.
vi.mock("./inbox/inbox-sync", () => ({ InboxSync: () => null }))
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
vi.mock("./workbench/mobile-assistant-screen", () => ({
  MobileAssistantScreen: () => <h1>assistant-screen</h1>,
}))
vi.mock("./me/mobile-me-screen", () => ({
  MobileMeScreen: () => <h1>Me</h1>,
}))
vi.mock("./workbench/mobile-tasks-screen", () => ({
  MobileTasksScreen: () => <h1>tasks-screen</h1>,
}))
vi.mock("./workbench/mobile-workbench-screen", () => ({
  MobileWorkbenchScreen: () => <h1>workbench-screen</h1>,
}))
vi.mock("./sessions/mobile-sessions-screen", () => ({
  MobileSessionsScreen: () => <div data-testid="sessions-screen" />,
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
  it("opens on the inbox and switches tabs in place", () => {
    renderShell()
    expect(
      screen.getByRole("button", { name: M.tabs.inbox, current: "page" })
    ).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: M.tabs.me }))
    expect(address()).toBe("/mobile?tab=me")
    expect(screen.getByRole("heading", { name: M.tabs.me })).toBeVisible()
    // The inbox stays mounted, hidden.
    expect(
      screen.getByRole("heading", { name: M.tabs.inbox, hidden: true })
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
      expect(address()).toBe("/mobile?tab=inbox&v=conv&id=42")
    )
    // The conversation layer on screen, no tab bar.
    expect(screen.queryByRole("navigation", { name: M.tabBar })).toBeNull()
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
  })

  it("does not show a conversation a file viewer covers", () => {
    h.viewerOpen = true
    window.history.replaceState(null, "", "/mobile?tab=inbox&v=conv&id=42")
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
    fireEvent.click(screen.getByRole("button", { name: M.tabs.sessions }))
    expect(address()).toBe("/mobile?tab=sessions")
    hydrate([42])
    await waitFor(() =>
      expect(address()).toBe("/mobile?tab=sessions&v=conv&id=42")
    )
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
    expect(address()).toBe("/mobile?tab=inbox")
  })

  it("keeps --kb-inset on the root", () => {
    renderShell()
    expect(document.documentElement.style.getPropertyValue("--kb-inset")).toBe(
      "0px"
    )
  })
})
