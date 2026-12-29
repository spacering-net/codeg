import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  /** What the search was last asked. */
  asked: null as ConversationSearchInput | null,
  answer: null as unknown as ConversationSearchOutput,
  mounts: 0,
}))
// The search itself has tests of its own (`use-conversation-search`).
vi.mock(
  "@/components/conversations/search/use-conversation-search",
  async () => {
    const { useEffect } = await import("react")
    return {
      useConversationSearch: (input: ConversationSearchInput) => {
        useEffect(() => {
          h.asked = input
        })
        useEffect(() => {
          h.mounts += 1
        }, [])
        return h.answer
      },
    }
  }
)

import type {
  ConversationSearchInput,
  ConversationSearchOutput,
} from "@/components/conversations/search/use-conversation-search"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import type { DbConversationSummary } from "@/lib/types"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"

import { MobileLayoutProvider } from "../mobile-layout"
import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileSearchScreen } from "./mobile-search-screen"

const M = enMessages.Mobile
const P = enMessages.ConversationSearch.phone

const NOTHING: ConversationSearchOutput = {
  hits: [],
  more: false,
  status: null,
  searching: false,
  failed: false,
}
const INDEXED = { enabled: true, building: false, done: 9, total: 9 }

function hit(
  id: number,
  patch: Partial<DbConversationSummary> = {},
  rest: Partial<ConversationSearchHit> = {}
): ConversationSearchHit {
  return {
    conversation: {
      id,
      folder_id: 7,
      title: `Conversation ${id}`,
      title_locked: false,
      agent_type: "codex",
      status: "completed",
      kind: "regular",
      model: null,
      git_branch: null,
      external_id: null,
      message_count: 2,
      child_count: 0,
      created_at: "2026-12-28T10:00:00Z",
      updated_at: "2026-12-28T10:00:00Z",
      pinned_at: null,
      ...patch,
    },
    title_matched: false,
    best: {
      match_id: id * 10,
      role: "agent",
      excerpt: "The \u0002loader\u0003 is wrong.",
      at: "2026-12-28T10:00:00Z",
    },
    matches: 1,
    ...rest,
  }
}

const FOLDER = {
  id: 7,
  name: "repo",
  alias: null,
  parent_id: null,
  kind: "regular",
  color: "inherit",
  group_id: null,
}
const FOLDERS = [
  FOLDER,
  { ...FOLDER, id: 8, name: "repo-fix", parent_id: 7 },
  { ...FOLDER, id: 9, name: "notes", alias: "Notes" },
]

function renderSearch() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <MobileLayoutProvider layout="compact">
          <MobileNavigatorProvider>
            <MobileSearchScreen />
          </MobileNavigatorProvider>
        </MobileLayoutProvider>
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
}

const box = () =>
  screen.getByRole<HTMLInputElement>("textbox", { name: P.title })

/** Types `words`, which are answered with `answer`. */
function type(words: string, answer: Partial<ConversationSearchOutput> = {}) {
  h.answer = { ...NOTHING, status: INDEXED, ...answer }
  fireEvent.change(box(), { target: { value: words } })
}

beforeEach(() => {
  h.asked = null
  h.answer = NOTHING
  h.mounts = 0
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    folders: FOLDERS as never,
    allFolders: FOLDERS as never,
    foldersHydrated: true,
    conversations: [
      hit(1).conversation,
      hit(2, { agent_type: "claude_code" }).conversation,
    ],
    conversationsHydrated: true,
  })
  useConversationJumpStore.setState({ jump: null })
  window.history.replaceState(null, "", "/mobile?tab=conversations&search=1")
})
afterEach(() => vi.useRealTimers())

describe("what the search shows", () => {
  it("says what it looks through before anything is typed", () => {
    renderSearch()
    expect(screen.getByText(P.hint)).toBeTruthy()
    expect(screen.queryByText(P.none)).toBeNull()
    expect(screen.queryByText(P.titlesOnly)).toBeNull()
    expect(screen.queryByRole("button", { name: P.clear })).toBeNull()
  })

  it("lists the results, each in a row a finger can hit", () => {
    renderSearch()
    type("loader", {
      hits: [
        hit(1, { folder_id: 8 }),
        hit(2, { folder_id: 99, kind: "chat" }),
        hit(3, { folder_id: 9 }),
      ],
    })
    const rows = screen.getAllByRole("button", { name: /Conversation \d/ })
    expect(rows).toHaveLength(3)
    expect(rows[0]).toHaveClass("min-h-12")
    // A worktree by its repository's name, a folder by its alias.
    expect(rows[0].textContent).toContain("repo")
    expect(rows[0].textContent).not.toContain("repo-fix")
    expect(rows[1].textContent).toContain(M.conversation.chat)
    expect(rows[2].textContent).toContain("Notes")
    expect(screen.queryByText(P.more)).toBeNull()
  })

  it("says that it is searching, and keeps the last results meanwhile", () => {
    renderSearch()
    type("lo", { status: null, searching: true })
    expect(screen.getByText(P.searching)).toBeTruthy()
    // Not known yet what was searched.
    expect(screen.queryByText(P.titlesOnly)).toBeNull()
    type("load", { hits: [hit(1)], searching: true })
    expect(screen.queryByText(P.searching)).toBeNull()
    expect(screen.getByRole("list", { name: P.results })).toHaveAttribute(
      "aria-busy",
      "true"
    )
  })

  it("says that there are more, and that the index is still being built", () => {
    renderSearch()
    type("loader", {
      hits: [hit(1)],
      more: true,
      status: { enabled: true, building: true, done: 320, total: 900 },
    })
    expect(screen.getByText(P.more)).toBeTruthy()
    expect(
      screen.getByText(
        P.building.replace("{done}", "320").replace("{total}", "900")
      )
    ).toBeTruthy()
  })

  it.each([
    ["turned off", { ...INDEXED, enabled: false }],
    ["with a server that has none", null],
  ])("says that only titles were searched, contents %s", (_, status) => {
    renderSearch()
    type("loader", {
      hits: [hit(1, {}, { best: null, title_matched: true, matches: 0 })],
      status,
    })
    expect(screen.getByText(P.titlesOnly)).toBeTruthy()
  })

  it("says that nothing was found", () => {
    renderSearch()
    type("loader")
    expect(screen.getByText(P.none)).toBeTruthy()
    // Everything was searched already.
    expect(screen.queryByRole("button", { name: P.searchAll })).toBeNull()
  })

  it("searches afresh after a failure", () => {
    renderSearch()
    type("loader", { status: null, failed: true })
    expect(screen.getByText(P.failed)).toBeTruthy()
    expect(screen.queryByText(P.none)).toBeNull()
    expect(screen.queryByText(P.titlesOnly)).toBeNull()
    const before = h.mounts
    h.answer = { ...NOTHING, status: INDEXED, hits: [hit(1)] }
    fireEvent.click(screen.getByRole("button", { name: M.conversations.retry }))
    expect(h.mounts).toBeGreaterThan(before)
    expect(h.asked?.query).toBe("loader")
    expect(screen.getByRole("button", { name: /Conversation 1/ })).toBeTruthy()
  })
})

describe("its box", () => {
  it("has the focus, and clears", () => {
    renderSearch()
    expect(box()).toHaveFocus()
    type("loader", { hits: [hit(1)] })
    expect(h.asked?.query).toBe("loader")
    act(() => box().blur())
    fireEvent.click(screen.getByRole("button", { name: P.clear }))
    expect(box()).toHaveValue("")
    expect(box()).toHaveFocus()
    expect(h.asked?.query).toBe("")
    expect(screen.getByText(P.hint)).toBeTruthy()
  })

  it("puts the keyboard away on its search key, not on one an IME takes", () => {
    renderSearch()
    fireEvent.keyDown(box(), { key: "Enter", keyCode: 229 })
    expect(box()).toHaveFocus()
    fireEvent.keyDown(box(), { key: "Enter", keyCode: 13 })
    expect(box()).not.toHaveFocus()
  })

  it("searches for a word when it is composed, or rests", () => {
    vi.useFakeTimers()
    renderSearch()
    fireEvent.compositionStart(box())
    type("ni")
    act(() => vi.advanceTimersByTime(500))
    type("nihao")
    act(() => vi.advanceTimersByTime(500))
    expect(box()).toHaveValue("nihao")
    expect(h.asked?.query).toBe("")
    type("你好")
    fireEvent.compositionEnd(box())
    expect(h.asked?.query).toBe("你好")

    // Android's keyboards compose every word, up to the next space.
    fireEvent.compositionStart(box())
    type("你好 loader")
    expect(h.asked?.query).toBe("你好")
    act(() => vi.advanceTimersByTime(700))
    expect(h.asked?.query).toBe("你好 loader")
  })
})

describe("a result", () => {
  const open = (result: ConversationSearchHit) => {
    renderSearch()
    type("loader", { hits: [result] })
    fireEvent.click(screen.getByRole("button", { name: /Conversation 5/ }))
    expect(window.location.search).toBe(
      "?tab=conversations&search=1&v=conv&id=5"
    )
    expect(box()).not.toHaveFocus()
    return useConversationJumpStore.getState().jump
  }

  it("opens its conversation at the message, its title matched or not", () => {
    expect(open(hit(5, {}, { title_matched: true }))).toMatchObject({
      conversationId: 5,
      target: { matchId: 50 },
    })
  })

  it("opens a conversation asked beside another as any other", () => {
    expect(open(hit(5, { kind: "ask", parent_id: 1 }))).toMatchObject({
      conversationId: 5,
      target: { matchId: 50 },
    })
  })

  it("opens the conversation as it is when only its title has the words", () => {
    expect(
      open(hit(5, {}, { title_matched: true, best: null, matches: 0 }))
    ).toBeNull()
  })
})

describe("its filter", () => {
  const openFilter = () =>
    fireEvent.click(screen.getByRole("button", { name: M.filter.title }))
  /** The sheet stays open (modal): what is under it is read past it. */
  const choice = (name: string | RegExp) =>
    screen.findByRole("button", { name })

  it("searches everywhere until a project is chosen, its worktrees with it", async () => {
    renderSearch()
    type("loader")
    expect(h.asked).toMatchObject({ folderIds: null, agentType: null })
    openFilter()
    expect(await choice(M.filter.all)).toHaveAttribute("aria-pressed", "true")
    // A worktree is no choice of its own.
    expect(screen.queryByRole("button", { name: "repo-fix" })).toBeNull()
    fireEvent.click(await choice("repo"))
    expect(h.asked).toMatchObject({ folderIds: [7, 8], agentType: null })
    expect(await choice("repo")).toHaveAttribute("aria-pressed", "true")
    fireEvent.click(await choice(M.filter.all))
    expect(h.asked?.folderIds).toBeNull()
  })

  it("narrows to one agent, and back to all when that finds nothing", async () => {
    renderSearch()
    type("loader")
    openFilter()
    fireEvent.click(await choice(/Codex/))
    expect(h.asked).toMatchObject({ folderIds: null, agentType: "codex" })
    fireEvent.click(
      screen.getByRole("button", { name: P.searchAll, hidden: true })
    )
    expect(h.asked?.agentType).toBeNull()
  })

  it("lets go of a project that is gone", async () => {
    renderSearch()
    type("loader")
    openFilter()
    fireEvent.click(await choice("Notes"))
    expect(h.asked?.folderIds).toEqual([9])
    act(() =>
      useAppWorkspaceStore.setState({
        folders: [FOLDER] as never,
        allFolders: [FOLDER] as never,
      })
    )
    // Not an empty list, which the server takes for every folder unsaid.
    expect(h.asked?.folderIds).toBeNull()
    expect(await choice(M.filter.all)).toHaveAttribute("aria-pressed", "true")
  })

  it("closes on a back, staying on the search", async () => {
    renderSearch()
    type("loader")
    openFilter()
    await choice("repo")
    await act(async () => {
      const popped = new Promise((resolve) =>
        window.addEventListener("popstate", resolve, { once: true })
      )
      window.history.back()
      await popped
    })
    expect(window.location.search).toBe("?tab=conversations&search=1")
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "repo" })).toBeNull()
    )
    expect(
      screen.getByRole("textbox", { name: P.title, hidden: true })
    ).toHaveValue("loader")
  })
})
