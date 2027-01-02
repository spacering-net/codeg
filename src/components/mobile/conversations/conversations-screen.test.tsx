import { act, fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  markConversationRead: vi.fn(),
  deleteConversation: vi.fn(),
  getInboxSummary: vi.fn(),
  listAllConversations: vi.fn(),
  updateConversationPinned: vi.fn(),
  updateConversationStatus: vi.fn(),
  toastError: vi.fn(),
  offerGuide: false,
  stops: [] as ConversationStop[],
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  markConversationRead: h.markConversationRead,
  deleteConversation: h.deleteConversation,
  getInboxSummary: h.getInboxSummary,
  listAllConversations: h.listAllConversations,
  updateConversationPinned: h.updateConversationPinned,
  updateConversationStatus: h.updateConversationStatus,
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: async () => [],
}))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: async () => null,
  listConversationStops: async () => h.stops,
}))
vi.mock("@/lib/api/onboarding", () => ({
  shouldOfferAgentGuide: async () => h.offerGuide,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [], fresh: true }),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: () => null,
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: async () => [
    {
      instance: "claude_code",
      launch: { type: "blocked", reason: "needs_sign_in" },
      auth: "signed_out",
      install: { type: "idle" },
      fix: "sign_in",
    },
  ],
  refreshAgentReadiness: vi.fn(async () => []),
  applyReadinessFix: vi.fn(),
  subscribeAgentReadiness: () => () => {},
}))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationStop } from "@/lib/agent-contract"
import type { DbConversationSummary, InboxItem } from "@/lib/types"
import { resetConversationStopsForTest } from "@/stores/conversation-stops-store"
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

import { MobileLayoutProvider, type MobileLayout } from "../mobile-layout"
import { MobileNavigatorProvider } from "../mobile-navigator"
import { ConversationsFilterSheet } from "./conversations-filter-sheet"
import { EMPTY_CONVERSATIONS_FILTER } from "./conversations-model"
import { ConversationsScreen } from "./conversations-screen"

const M = enMessages.Mobile
const I = M.conversations
const STATUS = enMessages.Folder.statusLabels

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
    status: "pending_review",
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

function renderConversations(layout: MobileLayout = "compact") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <MobileLayoutProvider layout={layout}>
          <MobileNavigatorProvider>
            <ConversationsScreen />
          </MobileNavigatorProvider>
        </MobileLayoutProvider>
      </MobileUiProvider>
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
  h.listAllConversations.mockReset()
  h.updateConversationPinned.mockReset()
  h.updateConversationStatus.mockReset()
  h.toastError.mockReset()
  h.offerGuide = false
  h.stops = []
  resetConversationStopsForTest()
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
      within(region(I.groups.unread)).getByText(STATUS.cancelled)
    ).toBeTruthy()
    // Its folder, and its branch when it is not the project's own.
    const recent = region(I.groups.recent)
    expect(within(recent).getByText("repo")).toBeTruthy()
    expect(within(recent).getByText(/feat\/x/)).toBeTruthy()
  })

  it("tells a turn that failed from one that was interrupted or stopped", () => {
    const status = "cancelled"
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [
          conv(1, { status, turn_failed: true }),
          conv(2, { status, cut_off_at: "2026-12-16T00:00:00Z" }),
          conv(3, { status }),
        ],
      })
    )
    renderConversations()
    publish([
      item(1, { bucket: "cancelled" }),
      item(2, { bucket: "cancelled" }),
      item(3, { bucket: "cancelled" }),
      // Not in the list here: an error is all there is to go by.
      item(4, { bucket: "cancelled", last_error: "quota" }),
      item(5, { bucket: "cancelled" }),
    ])
    const pill = (id: number, text: string) =>
      within(
        screen.getByRole("button", { name: new RegExp(`Conversation ${id}`) })
      ).getByText(text)
    expect(pill(1, STATUS.failed)).toHaveClass("text-destructive")
    expect(pill(2, STATUS.interrupted)).toHaveClass("text-destructive")
    expect(pill(3, STATUS.cancelled)).toHaveClass("text-muted-foreground")
    expect(pill(4, STATUS.failed)).toHaveClass("text-destructive")
    expect(pill(5, STATUS.cancelled)).toHaveClass("text-muted-foreground")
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

  it("shows how to get an agent while there is nothing and none is ready", async () => {
    h.offerGuide = true
    const G = enMessages.AgentReadiness.guide
    renderConversations()
    publish([])
    const guide = await screen.findByRole("region", { name: G.title })
    // Its row's name (its icon has the name for a title, too).
    expect(
      await within(guide).findByText("Claude Code", { selector: "div" })
    ).toBeTruthy()
    expect(screen.getByText(I.empty)).toBeTruthy()
    // Only while there is nothing: a new conversation's screen has it too.
    act(() => useAppWorkspaceStore.setState({ conversations: [conv(1)] }))
    expect(screen.queryByRole("region", { name: G.title })).toBeNull()
  })

  it("leaves the agent guide to the screen beside it on a tablet", async () => {
    h.offerGuide = true
    renderConversations("split")
    publish([])
    expect(screen.getByText(I.empty)).toBeTruthy()
    await act(async () => {})
    expect(
      screen.queryByRole("region", {
        name: enMessages.AgentReadiness.guide.title,
      })
    ).toBeNull()
  })

  it("waits for the conversations before saying there are none", () => {
    act(() => useAppWorkspaceStore.setState({ conversationsHydrated: false }))
    renderConversations()
    publish([])
    expect(screen.queryByText(I.empty)).toBeNull()
    act(() => useAppWorkspaceStore.setState({ conversationsHydrated: true }))
    expect(screen.getByText(I.empty)).toBeTruthy()
  })

  it("does not say there are none when they did not load", async () => {
    h.listAllConversations.mockRejectedValueOnce(new Error("lost"))
    renderConversations()
    publish([])
    await act(() => useAppWorkspaceStore.getState().refreshConversations())
    expect(screen.queryByText(I.empty)).toBeNull()
    expect(screen.getByText(I.loadFailed)).toBeTruthy()

    h.listAllConversations.mockResolvedValueOnce([conv(1)])
    fireEvent.click(screen.getByRole("button", { name: I.retry }))
    expect(
      await screen.findByRole("button", { name: /Conversation 1/ })
    ).toBeTruthy()
    expect(screen.queryByText(I.loadFailed)).toBeNull()
  })

  it("opens a row's conversation as the pushed screen", () => {
    renderConversations()
    publish([item(4)])
    fireEvent.click(screen.getByRole("button", { name: /Conversation 4/ }))
    expect(window.location.search).toBe("?tab=conversations&v=conv&id=4")
  })

  it("opens the search from its header", () => {
    renderConversations()
    publish([])
    fireEvent.click(
      screen.getByRole("button", {
        name: enMessages.ConversationSearch.phone.title,
      })
    )
    expect(window.location.search).toBe("?tab=conversations&search=1")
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

  it("shows them read from the tap on, whatever is published meanwhile", async () => {
    h.markConversationRead.mockReturnValue(new Promise(() => {}))
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [
          conv(4, { turn_ended_at: 1004 }),
          conv(5, { turn_ended_at: 1005 }),
          // Unseen too, past the end of the inbox's list.
          conv(6, { turn_ended_at: 1006 }),
        ],
      })
    )
    renderConversations()
    const needs = item(2, { bucket: "needs_you" })
    publish([needs, item(4), item(5)])
    const unreadMarks = () => screen.queryAllByText(I.unread).length
    expect(unreadMarks()).toBeGreaterThan(0)
    fireEvent.click(screen.getByRole("button", { name: I.markAllRead }))
    const settled = () => {
      expect(screen.queryByRole("region", { name: I.groups.unread })).toBeNull()
      expect(region(I.groups.needs_you)).toBeTruthy()
      expect(
        within(region(I.groups.recent)).getAllByRole("listitem")
      ).toHaveLength(3)
      expect(within(region(I.groups.recent)).queryAllByText(I.unread)).toEqual(
        []
      )
    }
    settled()
    expect(h.markConversationRead).toHaveBeenCalledWith(6, 1006)
    // The backend is only part of the way through.
    publish([needs, item(5), item(6)])
    settled()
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
    ).toEqual({
      scope: { kind: "folder", folderId: 7 },
      tagIds: [],
      showCompleted: false,
    })
    fireEvent.click(
      screen.getByRole("button", {
        name: new RegExp(`^${M.filter.all}`),
        hidden: true,
      })
    )
    expect(screen.getByText("Conversation 10")).toBeTruthy()
    expect(localStorage.getItem("codeg:mobile-conversations-filter")).toBeNull()
  })

  it("leaves the completed out until the filter shows them, remembered", async () => {
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [
          conv(1),
          conv(2, { status: "completed" }),
          // The pin wins, and so does a turn that waits on the person.
          conv(3, { status: "completed", pinned_at: "2026-12-16T00:00:00Z" }),
          conv(4, { status: "completed" }),
          // Its turn is unseen in an inbox from before it was completed.
          conv(5, { status: "completed" }),
        ],
      })
    )
    const { unmount } = renderConversations()
    publish([item(4, { bucket: "needs_you" }), item(5)])
    expect(screen.getByText("Conversation 1")).toBeTruthy()
    expect(screen.queryByText("Conversation 2")).toBeNull()
    expect(screen.getByText("Conversation 3")).toBeTruthy()
    expect(screen.getByText("Conversation 4")).toBeTruthy()
    expect(screen.queryByText("Conversation 5")).toBeNull()

    fireEvent.click(screen.getByRole("button", { name: M.filter.title }))
    const all = await screen.findByRole("button", {
      name: new RegExp(`^${M.filter.all}`),
    })
    expect(all.textContent).toContain("3")
    fireEvent.click(
      screen.getByRole("switch", {
        name: enMessages.Folder.sidebar.showCompleted,
      })
    )
    expect(screen.getByText("Conversation 2")).toBeTruthy()
    expect(screen.getByText("Conversation 5")).toBeTruthy()
    expect(all.textContent).toContain("5")

    unmount()
    renderConversations()
    expect(screen.getByText("Conversation 2")).toBeTruthy()
  })

  it("does not say there are none when all there are is completed", () => {
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [conv(2, { status: "completed" })],
      })
    )
    renderConversations()
    publish([])
    expect(screen.queryByText(I.empty)).toBeNull()
    expect(screen.getByText(I.emptyFiltered)).toBeTruthy()
  })

  it("marks one completed from its menu, and open again", async () => {
    const C = enMessages.Folder.conversationCard
    h.updateConversationStatus.mockResolvedValue(undefined)
    localStorage.setItem(
      "codeg:mobile-conversations-filter",
      JSON.stringify({ showCompleted: true })
    )
    act(() => useAppWorkspaceStore.setState({ conversations: [conv(9)] }))
    renderConversations()
    publish([])
    const choose = async (name: string) => {
      fireEvent.contextMenu(
        screen.getByRole("button", { name: /Conversation 9/, hidden: true })
      )
      await act(async () => {
        fireEvent.click(await screen.findByRole("button", { name }))
      })
    }
    await choose(C.markCompleted)
    expect(h.updateConversationStatus).toHaveBeenLastCalledWith(9, "completed")
    expect(useAppWorkspaceStore.getState().conversations[0].status).toBe(
      "completed"
    )
    await choose(C.reopen)
    expect(h.updateConversationStatus).toHaveBeenLastCalledWith(
      9,
      "in_progress"
    )
  })

  it("tells the stopped ones apart: which asks, which goes on by itself", async () => {
    h.stops = [
      {
        conversation_id: 2,
        attempt_id: "a1",
        instance: "codex@work",
        reason: "usage_limit",
        phase: "waiting",
        until: new Date(Date.now() + 2 * 3_600_000).toISOString(),
      },
    ]
    act(() =>
      useAppWorkspaceStore.setState({ conversations: [conv(1), conv(2)] })
    )
    renderConversations()
    publish([
      item(1, {
        bucket: "needs_you",
        blocking: {
          kind: "source",
          preview: "Work",
          since: "2026-12-16T00:00:00Z",
        },
      }),
      item(2, { bucket: "running", running_since: "2026-12-16T00:00:00Z" }),
    ])
    expect(await screen.findByText(M.row.waiting)).toBeTruthy()
    expect(
      within(region(I.groups.needs_you)).getByText(M.row.needs.source)
    ).toBeTruthy()
  })

  it("fetches the list again when the backend refuses", async () => {
    const refreshConversations = vi.fn().mockResolvedValue(undefined)
    h.updateConversationStatus.mockRejectedValue(new Error("no"))
    vi.spyOn(console, "error").mockImplementationOnce(() => {})
    act(() =>
      useAppWorkspaceStore.setState({
        conversations: [conv(9)],
        refreshConversations,
      })
    )
    renderConversations()
    publish([])
    fireEvent.contextMenu(
      screen.getByRole("button", { name: /Conversation 9/ })
    )
    await act(async () => {
      fireEvent.click(
        await screen.findByRole("button", {
          name: enMessages.Folder.conversationCard.markCompleted,
        })
      )
    })
    expect(screen.queryByText("Conversation 9")).toBeNull()
    expect(refreshConversations).toHaveBeenCalled()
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
