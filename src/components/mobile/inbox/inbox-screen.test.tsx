import { act, fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  markConversationRead: vi.fn(),
  deleteConversation: vi.fn(),
  getInboxSummary: vi.fn(),
  toastError: vi.fn(),
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  markConversationRead: h.markConversationRead,
  deleteConversation: h.deleteConversation,
  getInboxSummary: h.getInboxSummary,
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))

import enMessages from "@/i18n/messages/en.json"
import type { InboxItem } from "@/lib/types"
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
import { InboxScreen } from "./inbox-screen"

const M = enMessages.Mobile
const I = M.inbox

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

function publish(items: InboxItem[]) {
  act(() => applyInboxSummary({ items, counts: inboxCountsOf(items) }))
}

function renderInbox() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <InboxScreen />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  __resetInboxStoreForTests()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: [{ id: 7, name: "repo" }] as never,
  })
  h.markConversationRead.mockReset()
  h.deleteConversation.mockReset()
  h.getInboxSummary.mockReset()
  h.toastError.mockReset()
  window.history.replaceState(null, "", "/mobile")
})

describe("InboxScreen", () => {
  it("groups rows in priority order and says what each waits on", () => {
    renderInbox()
    publish([
      item(1, {
        bucket: "needs_you",
        blocking: {
          kind: "permission",
          preview: "rm -rf build",
          since: "2026-12-16T00:00:00Z",
        },
        pending_count: 2,
      }),
      item(2, {
        bucket: "running",
        running_since: "2026-12-16T00:00:00Z",
        child_count: 1,
      }),
      item(3, { bucket: "cancelled", last_error: "rate limited" }),
      item(4, { bucket: "done" }),
    ])
    const headings = screen
      .getAllByRole("heading", { level: 2 })
      .map((el) => el.textContent)
    expect(headings).toEqual([
      `${I.groups.needs_you}1`,
      `${I.groups.running}1`,
      `${I.groups.cancelled}1`,
      `${I.groups.done}1`,
    ])
    const needs = screen.getByRole("region", { name: I.groups.needs_you })
    expect(within(needs).getByText("rm -rf build")).toBeTruthy()
    expect(within(needs).getByText("+2 more")).toBeTruthy()
    expect(within(needs).getByText("repo")).toBeTruthy()
    const running = screen.getByRole("region", { name: I.groups.running })
    expect(within(running).getByText("1 subtask")).toBeTruthy()
    const cancelled = screen.getByRole("region", { name: I.groups.cancelled })
    expect(within(cancelled).getByText("rate limited")).toBeTruthy()
  })

  it("says so when nothing is waiting", () => {
    renderInbox()
    publish([])
    expect(screen.getByText(I.empty)).toBeTruthy()
  })

  it("opens a row's conversation as the pushed screen", () => {
    renderInbox()
    publish([item(4)])
    fireEvent.click(screen.getByRole("button", { name: /Conversation 4/ }))
    expect(window.location.search).toBe("?tab=inbox&v=conv&id=4")
  })

  it("marks a finished row read from its actions", async () => {
    h.markConversationRead.mockResolvedValue(undefined)
    renderInbox()
    publish([item(4), item(5)])
    fireEvent.click(screen.getAllByRole("button", { name: I.more })[0])
    await act(async () => {
      fireEvent.click(await screen.findByRole("button", { name: I.markRead }))
    })
    expect(h.markConversationRead).toHaveBeenCalledWith(4, 1004)
    expect(
      useInboxStore.getState().summary?.items.map((i) => i.conversation_id)
    ).toEqual([5])
  })

  it("offers no actions on a row that waits or runs", () => {
    renderInbox()
    publish([
      item(1, {
        bucket: "needs_you",
        blocking: { kind: "question", preview: "?", since: "x" },
      }),
      item(2, { bucket: "running" }),
    ])
    expect(screen.queryByRole("button", { name: I.more })).toBeNull()
  })
})
