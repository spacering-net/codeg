import { act, fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  markConversationRead: vi.fn(),
  deleteConversation: vi.fn(),
  getInboxSummary: vi.fn(),
  updateConversationPinned: vi.fn(),
  toastError: vi.fn(),
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  markConversationRead: h.markConversationRead,
  deleteConversation: h.deleteConversation,
  getInboxSummary: h.getInboxSummary,
  updateConversationPinned: h.updateConversationPinned,
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))

import enMessages from "@/i18n/messages/en.json"
import type { DbConversationSummary, InboxItem } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  __resetInboxStoreForTests,
  applyInboxSummary,
  inboxCountsOf,
  useInboxStore,
} from "@/stores/inbox-store"

import { MobileNavigatorProvider } from "../mobile-navigator"
import { ConversationsFilterSheet } from "./conversations-filter-sheet"
import { EMPTY_CONVERSATIONS_FILTER } from "./conversations-model"
import { ConversationsScreen } from "./conversations-screen"

const M = enMessages.Mobile
const I = M.conversations

function item(id: number, patch: Partial<InboxItem> = {}): InboxItem {
  return {
    conversation_id: id,
    folder_id: 7,
    agent_type: "codex",
    kind: "regular",
    title: `Conversation ${id}`,
    bucket: "done",
    blocking: null,
    running_since: null,
    pending_count: 0,
    child_count: 0,
    unread: true,
    last_error: null,
    turn_ended_at: 1000 + id,
    updated_at: "2026-12-16T00:00:00Z",
    ...patch,
  }
}

function conv(
  id: number,
  patch: Partial<DbConversationSummary> = {}
): DbConversationSummary {
  return {
    id,
    folder_id: 7,
    title: `Conversation ${id}`,
    title_locked: false,
    agent_type: "codex",
    status: "completed",
    kind: "regular",
    model: null,
    git_branch: "main",
    external_id: null,
    message_count: 2,
    child_count: 0,
    created_at: "2026-12-10T00:00:00Z",
    updated_at: "2026-12-10T00:00:00Z",
    pinned_at: null,
    parent_id: null,
    ...patch,
  }
}

function publish(items: InboxItem[]) {
  act(() => applyInboxSummary({ items, counts: inboxCountsOf(items) }))
}

function renderConversations() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <ConversationsScreen />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

const FOLDER = {
  id: 7,
  name: "repo",
  alias: null,
  parent_id: null,
  kind: "regular",
  git_branch: "main",
  color: "inherit",
  group_id: null,
}

beforeEach(() => {
  __resetInboxStoreForTests()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: [FOLDER] as never,
    allFolders: [FOLDER] as never,
    foldersHydrated: true,
    conversations: [],
    conversationsHydrated: true,
  })
  window.localStorage.clear()
  h.markConversationRead.mockReset()
  h.deleteConversation.mockReset()
  h.getInboxSummary.mockReset()
  h.updateConversationPinned.mockReset()
  h.toastError.mockReset()
  window.history.replaceState(null, "", "/mobile")
})

const region = (name: string) => screen.getByRole("region", { name })

describe("ConversationsScreen", () => {
  it("lists the pinned, the live groups and the rest, each once", () => {
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [
          conv(1, { pinned_at: "2026-12-16T00:00:00Z" }),
          conv(2),
          conv(3),
          conv(9, { git_branch: "feat/x" }),
        ],
      })
    )
    renderConversations()
    publish([
      // Pinned and running: in the pinned group, its badge says it runs.
      item(1, { bucket: "running", running_since: "2026-12-16T00:00:00Z" }),
      item(2, {
        bucket: "needs_you",
        blocking: {
          kind: "permission",
          preview: "rm -rf build",
          since: "2026-12-16T00:00:00Z",
        },
      }),
      item(3, { bucket: "cancelled" }),
    ])
    const names = (r: HTMLElement) =>
      within(r)
        .queryAllByRole("button", { name: /Conversation/ })
        .map((b) => b.textContent?.match(/Conversation \d/)?.[0])
    expect(names(region(I.groups.pinned))).toEqual(["Conversation 1"])
    expect(names(region(I.groups.needs_you))).toEqual(["Conversation 2"])
    expect(names(region(I.groups.unread))).toEqual(["Conversation 3"])
    expect(names(region(I.groups.recent))).toEqual(["Conversation 9"])
    expect(screen.queryByRole("region", { name: I.groups.running })).toBeNull()
    // What a row waits on is its pill; the command itself is not shown.
    const needs = region(I.groups.needs_you)
    expect(within(needs).getByText(M.row.needs.permission)).toBeTruthy()
    expect(within(needs).queryByText("rm -rf build")).toBeNull()
    expect(
      within(region(I.groups.unread)).getByText(M.row.cancelled)
    ).toBeTruthy()
    // Its folder, and its branch when it is not the project's own.
    const recent = region(I.groups.recent)
    expect(within(recent).getByText("repo")).toBeTruthy()
    expect(within(recent).getByText(/feat\/x/)).toBeTruthy()
  })

  it("shows another page of the past while there is one, and goes back to the first", () => {
    const S = enMessages.Folder.sidebar
    const more = (count: number) =>
      S.showMoreRecent.replace("{count}", String(count))
    const reset = S.resetRecentLimit.replace("{count}", "20")
    useAppWorkspaceStore.setState({
      conversations: Array.from({ length: 45 }, (_, i) => conv(i + 1)),
    })
    renderConversations()
    publish([])
    const shown = () =>
      within(region(I.groups.recent)).getAllByRole("listitem").length
    expect(shown()).toBe(20)
    expect(screen.queryByRole("button", { name: reset })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: more(25) }))
    expect(shown()).toBe(40)
    fireEvent.click(screen.getByRole("button", { name: more(5) }))
    expect(shown()).toBe(45)
    // All out: only the way back is left.
    expect(screen.queryByRole("button", { name: /^Show more/ })).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: reset }))
    expect(shown()).toBe(20)
    expect(screen.queryByRole("button", { name: reset })).toBeNull()
  })

  it("says so when there is nothing at all", () => {
    renderConversations()
    publish([])
    expect(screen.getByText(I.empty)).toBeTruthy()
  })

  it("waits for the conversations before saying there are none", () => {
    act(() => useAppWorkspaceStore.setState({ conversationsHydrated: false }))
    renderConversations()
    publish([])
    expect(screen.queryByText(I.empty)).toBeNull()
    act(() => useAppWorkspaceStore.setState({ conversationsHydrated: true }))
    expect(screen.getByText(I.empty)).toBeTruthy()
  })

  it("opens a row's conversation as the pushed screen", () => {
    renderConversations()
    publish([item(4)])
    fireEvent.click(screen.getByRole("button", { name: /Conversation 4/ }))
    expect(window.location.search).toBe("?tab=conversations&v=conv&id=4")
  })

  it("marks the unseen ends read, all at once", async () => {
    h.markConversationRead.mockResolvedValue(undefined)
    renderConversations()
    publish([item(4), item(5)])
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: I.markAllRead }))
    })
    expect(h.markConversationRead).toHaveBeenCalledWith(4, 1004)
    expect(h.markConversationRead).toHaveBeenCalledWith(5, 1005)
    expect(useInboxStore.getState().summary?.items).toEqual([])
  })

  it("marks one read from a long press's menu", async () => {
    h.markConversationRead.mockResolvedValue(undefined)
    renderConversations()
    publish([item(4), item(5)])
    fireEvent.contextMenu(
      screen.getByRole("button", { name: /Conversation 4/ })
    )
    await act(async () => {
      fireEvent.click(await screen.findByRole("button", { name: I.markRead }))
    })
    expect(h.markConversationRead).toHaveBeenCalledWith(4, 1004)
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([5])
  })

  it("filters by a project; every conversation again clears it", async () => {
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [conv(9), conv(10, { kind: "chat", folder_id: 99 })],
      })
    )
    renderConversations()
    publish([])
    fireEvent.click(screen.getByRole("button", { name: M.filter.title }))
    fireEvent.click(await screen.findByRole("button", { name: /^repo/ }))
    // The sheet stays open (modal) for the next choice: read past it.
    expect(screen.queryByText("Conversation 10")).toBeNull()
    expect(screen.getByText("Conversation 9")).toBeTruthy()
    expect(
      JSON.parse(localStorage.getItem("codeg:mobile-conversations-filter")!)
    ).toEqual({ scope: { kind: "folder", folderId: 7 }, tagIds: [] })
    fireEvent.click(
      screen.getByRole("button", {
        name: new RegExp(`^${M.filter.all}`),
        hidden: true,
      })
    )
    expect(screen.getByText("Conversation 10")).toBeTruthy()
    expect(localStorage.getItem("codeg:mobile-conversations-filter")).toBeNull()
  })

  it("closes the filter on a back, staying on the list", async () => {
    window.history.replaceState(null, "", "/mobile?tab=conversations")
    const onOpenChange = vi.fn()
    const { unmount } = render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <ConversationsFilterSheet
          open
          onOpenChange={onOpenChange}
          filter={EMPTY_CONVERSATIONS_FILTER}
          onChange={vi.fn()}
          countOf={() => 0}
        />
      </NextIntlClientProvider>
    )
    await act(async () => {
      const popped = new Promise((resolve) =>
        window.addEventListener("popstate", resolve, { once: true })
      )
      window.history.back()
      await popped
    })
    expect(onOpenChange).toHaveBeenCalledWith(false)
    expect(window.location.search).toBe("?tab=conversations")
    unmount()
  })
})
