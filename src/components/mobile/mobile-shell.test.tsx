import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  toastError: vi.fn(),
  viewerOpen: false,
  hostMounts: 0,
  hits: [] as ConversationSearchHit[],
  setTerminalOpen: null as null | ((open: boolean) => void),
}))
// No terminals, unless a test wants to hear the sheet put away.
vi.mock("@/contexts/terminal-context", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/contexts/terminal-context")>()),
  useOptionalTerminalContext: () =>
    h.setTerminalOpen && {
      isOpen: false,
      tabs: [],
      exitedTerminals: new Set(),
      setOpen: h.setTerminalOpen,
    },
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
// Asked by the conversations' list and the empty screen beside it; each has
// tests of its own.
vi.mock("@/lib/api/onboarding", () => ({
  shouldOfferAgentGuide: async () => false,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({ agents: [], fresh: true }),
}))
vi.mock("@/stores/sources-store", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/stores/sources-store")>()),
  useSources: () => ({
    kinds: null,
    current: null,
    error: null,
    refresh: vi.fn(),
  }),
}))
// The conversations list's own tests cover its sync; here it would only reach a backend.
vi.mock("./conversations/inbox-sync", () => ({ InboxSync: () => null }))
// Finds `h.hits` for any words.
vi.mock("@/components/conversations/search/use-conversation-search", () => ({
  useConversationSearch: ({ query }: { query: string }) => ({
    hits: query ? h.hits : [],
    more: false,
    status: { enabled: true, building: false, done: 9, total: 9 },
    searching: false,
    failed: false,
  }),
}))
// The screens' own tests cover them; here only where the shell puts them.
vi.mock("./conversation/mobile-conversation-host", async () => {
  const { useEffect } = await import("react")
  return {
    MobileConversationHost: ({
      shown,
      covered,
    }: {
      shown: boolean
      covered?: boolean
    }) => {
      useEffect(() => {
        h.hostMounts += 1
      }, [])
      return (
        <div
          data-testid="conversation-host"
          data-shown={String(shown && !covered)}
        />
      )
    },
  }
})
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
  MobileSettingsScreen: () => <h1>settings-screen</h1>,
}))
vi.mock("./settings/mobile-settings-section-screen", () => ({
  MobileSettingsSectionScreen: ({
    view,
  }: {
    view: { section: string; sub: string | null }
  }) => <h1>{`settings-page:${view.section}:${view.sub ?? ""}`}</h1>,
}))
vi.mock("./workbench/mobile-tasks-screen", () => ({
  MobileTasksScreen: () => <h1>tasks-screen</h1>,
}))
vi.mock("./workbench/mobile-workbench-screen", async () => {
  // Its header, whose ← the list's switch takes the place of beside a list.
  const { MobileTopBar } = await import("./mobile-top-bar")
  return {
    MobileWorkbenchScreen: () => (
      <MobileTopBar title="workbench-screen" onBack={() => {}} />
    ),
  }
})

import enMessages from "@/i18n/messages/en.json"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"

import { openInMobileSettings } from "@/lib/mobile-settings-opener"

import { MobileShell } from "./mobile-shell"

const M = enMessages.Mobile
const P = enMessages.ConversationSearch.phone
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

/** A viewport of `width` for the layout's media queries, which a resize
 *  tells. */
const viewport = (() => {
  let width = 390
  const listeners = new Set<() => void>()
  const original = window.matchMedia
  return {
    set(next: number) {
      width = next
      window.matchMedia = ((query: string) => {
        const min = /min-width: (\d+)px/.exec(query)
        return {
          matches: min ? width >= Number(min[1]) : false,
          media: query,
          addEventListener: (_: string, cb: () => void) => listeners.add(cb),
          removeEventListener: (_: string, cb: () => void) =>
            listeners.delete(cb),
        }
      }) as unknown as typeof window.matchMedia
      act(() => listeners.forEach((cb) => cb()))
    },
    reset() {
      listeners.clear()
      window.matchMedia = original
    },
  }
})()

beforeEach(() => {
  h.toastError.mockReset()
  h.viewerOpen = false
  h.hostMounts = 0
  h.hits = []
  h.setTerminalOpen = null
  localStorage.removeItem("codeg:mobile-list-hidden")
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    foldersHydrated: false,
    conversationsLoading: true,
  })
  window.history.replaceState(null, "", "/mobile")
})
afterEach(() => {
  document.documentElement.style.removeProperty("--kb-inset")
  viewport.reset()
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
    expect(
      screen.getByRole("heading", { name: "settings-screen" })
    ).toBeVisible()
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

  it("opens a Settings page in place of a Settings window, while it is here", () => {
    const { unmount } = renderShell()
    let opened = false
    act(() => {
      opened = openInMobileSettings({ section: "agents", agentType: "codex" })
    })
    expect(opened).toBe(true)
    expect(address()).toBe(
      "/mobile?tab=conversations&v=settings&s=agents&sub=codex"
    )
    expect(
      screen.getByRole("heading", { name: "settings-page:agents:codex" })
    ).toBeVisible()
    // One of the agent's connections is its own level.
    act(() => {
      openInMobileSettings({
        section: "agents",
        agentType: "codex",
        source: "codex@work",
      })
    })
    expect(new URLSearchParams(window.location.search).get("sub")).toBe(
      "codex/codex@work"
    )
    // Only the agents page takes an agent.
    act(() => {
      openInMobileSettings({ section: "system", agentType: "codex" })
    })
    expect(address()).toBe("/mobile?tab=conversations&v=settings&s=system")
    // A page the phone leaves out, or none named: the Settings tab.
    act(() => {
      openInMobileSettings({ section: "shortcuts" })
    })
    expect(address()).toBe("/mobile?tab=settings")
    unmount()
    expect(openInMobileSettings({ section: "agents" })).toBe(false)
  })

  it("puts the terminal's sheet away for what is opened under it", () => {
    const setOpen = vi.fn()
    h.setTerminalOpen = setOpen
    const go = (search: string) =>
      act(() => {
        window.history.replaceState(null, "", `/mobile${search}`)
        window.dispatchEvent(new PopStateEvent("popstate"))
      })
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&v=new&chat=1"
    )
    const { rerender } = renderShell()
    // A terminal restored with the page stays; so does one opened over a
    // draft, which becomes its conversation once sent.
    go("?tab=conversations&v=conv&id=42")
    expect(setOpen).not.toHaveBeenCalled()
    // Another conversation (a notification's), pushed over a draft too.
    go("?tab=conversations&v=conv&id=43")
    expect(setOpen.mock.calls).toEqual([[false]])
    go("?tab=conversations&v=new&chat=1")
    setOpen.mockClear()
    act(() => {
      window.history.pushState(
        { codegMobileDepth: 1 },
        "",
        "/mobile?tab=conversations&v=conv&id=44"
      )
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    expect(setOpen.mock.calls).toEqual([[false]])
    // A page or file opened from a link in the terminal.
    setOpen.mockClear()
    h.viewerOpen = true
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileShell />
      </NextIntlClientProvider>
    )
    expect(setOpen.mock.calls).toEqual([[false]])
  })

  it("keeps --kb-inset on the root", () => {
    renderShell()
    expect(document.documentElement.style.getPropertyValue("--kb-inset")).toBe(
      "0px"
    )
  })
})

describe("MobileShell, side by side", () => {
  const listHeading = () =>
    screen.getByRole("heading", { name: M.tabs.conversations, hidden: true })

  it("shows the list with nothing beside it until a row is picked", () => {
    viewport.set(820)
    renderShell()
    expect(listHeading()).toBeVisible()
    expect(screen.getByText(M.split.emptyConversations)).toBeVisible()
    // The bar at the list's foot.
    expect(screen.getByRole("navigation", { name: M.tabBar })).toBeTruthy()
  })

  it("shows a screen beside the list of the tab it belongs to", () => {
    viewport.set(820)
    window.history.replaceState(null, "", "/mobile?tab=settings&v=conv&id=42")
    renderShell()
    expect(listHeading()).toBeVisible()
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
    expect(
      screen.getByRole("button", {
        name: M.tabs.conversations,
        current: "page",
      })
    ).toBeTruthy()
  })

  it("puts the list away beside a screen, and only there", () => {
    viewport.set(820)
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=assistant&v=page&route=forge"
    )
    renderShell()
    expect(
      screen.getByRole("heading", { name: "settings-screen" })
    ).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: M.split.hideList }))
    expect(
      screen.getByRole("heading", { name: "settings-screen", hidden: true })
    ).not.toBeVisible()
    expect(localStorage.getItem("codeg:mobile-list-hidden")).toBe("1")
    // Nothing beside it: the list is the way in.
    act(() => {
      window.history.replaceState(null, "", "/mobile?tab=settings")
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    expect(
      screen.getByRole("heading", { name: "settings-screen" })
    ).toBeVisible()
  })

  it("gives the tasks the width, their settings over it with ←", () => {
    viewport.set(820)
    window.history.replaceState(null, "", "/mobile?tab=tasks")
    renderShell()
    expect(screen.getByRole("heading", { name: "tasks-screen" })).toBeVisible()
    expect(screen.queryByText(M.split.emptyConversations)).toBeNull()
  })

  it("puts the tabs on a rail on a wide screen", () => {
    viewport.set(1180)
    renderShell()
    const navs = screen.getAllByRole("navigation", { name: M.tabBar })
    expect(navs).toHaveLength(1)
    fireEvent.click(screen.getByRole("button", { name: M.tabs.settings }))
    expect(address()).toBe("/mobile?tab=settings")
    expect(screen.getByText(M.split.emptySettings)).toBeVisible()
  })

  it("keeps the conversation mounted as the width crosses the breaks", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&v=conv&id=42"
    )
    viewport.set(390)
    renderShell()
    expect(h.hostMounts).toBe(1)
    viewport.set(820)
    viewport.set(1180)
    viewport.set(390)
    expect(h.hostMounts).toBe(1)
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
  })
})

describe("MobileShell, the search", () => {
  const box = () =>
    screen.getByRole<HTMLInputElement>("textbox", {
      name: P.title,
      hidden: true,
    })
  const result = (name: string) =>
    screen.getByRole("button", { name: new RegExp(name) })
  /** What the results scroll in. */
  const scroller = (row: HTMLElement) =>
    row.closest<HTMLElement>(".overflow-y-auto")!
  const listHeading = () =>
    screen.getByRole("heading", { name: M.tabs.conversations, hidden: true })

  async function goBack() {
    await act(async () => {
      const popped = new Promise((resolve) =>
        window.addEventListener("popstate", resolve, { once: true })
      )
      window.history.back()
      await popped
    })
  }

  beforeEach(() => {
    useConversationJumpStore.setState({ jump: null })
    h.hits = [7, 8].map((id) => ({
      conversation: {
        id,
        folder_id: 3,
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
      },
      title_matched: false,
      best: {
        match_id: id * 10,
        role: "agent",
        excerpt: "The \u0002loader\u0003 is wrong.",
        at: "2026-12-28T10:00:00Z",
      },
      matches: 1,
    }))
  })
  afterEach(() => {
    delete (window as { __codegShell?: unknown }).__codegShell
  })

  it("takes the list's place, ready to type in, until a back", async () => {
    renderShell()
    fireEvent.click(screen.getByRole("button", { name: P.title }))
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    // Within the tap: iOS brings up no keyboard for a later focus.
    expect(box()).toHaveFocus()
    expect(box()).toBeVisible()
    expect(listHeading()).not.toBeVisible()
    expect(screen.queryByRole("navigation", { name: M.tabBar })).toBeNull()
    await goBack()
    expect(address()).toBe("/mobile?tab=conversations")
    expect(listHeading()).toBeVisible()
    expect(screen.queryByRole("textbox", { name: P.title })).toBeNull()
  })

  it("is as it was left when a conversation opened from it goes back", async () => {
    renderShell()
    fireEvent.click(screen.getByRole("button", { name: P.title }))
    fireEvent.change(box(), { target: { value: "loader" } })
    const row = result("Conversation 8")
    scroller(row).scrollTop = 120
    fireEvent.click(row)
    expect(address()).toBe("/mobile?tab=conversations&search=1&v=conv&id=8")
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
    expect(box()).not.toBeVisible()
    expect(useConversationJumpStore.getState().jump).toMatchObject({
      conversationId: 8,
      target: { matchId: 80 },
    })

    await goBack()
    expect(address()).toBe("/mobile?tab=conversations&search=1")
    expect(box()).toBeVisible()
    expect(box()).toHaveValue("loader")
    // The very rows, never mounted again, where they were scrolled to.
    expect(result("Conversation 8")).toBe(row)
    expect(scroller(row).scrollTop).toBe(120)
  })

  it("opens from its address, with the list to go back to", () => {
    window.history.replaceState(null, "", "/mobile?tab=conversations&search=1")
    renderShell()
    expect(box()).toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: M.back }))
    expect(address()).toBe("/mobile?tab=conversations")
    expect(listHeading()).toBeVisible()
  })

  it("keeps the last result above the keyboard", () => {
    // jsdom lays nothing out: what holds is that the keyboard's height is
    // taken off the screen the results scroll in, not off the page.
    Object.assign(window, { __codegShell: { keyboardInset: 300 } })
    window.history.replaceState(null, "", "/mobile?tab=conversations&search=1")
    renderShell()
    fireEvent.change(box(), { target: { value: "loader" } })
    expect(document.documentElement.style.getPropertyValue("--kb-inset")).toBe(
      "300px"
    )
    const screenOf = box().closest("section")!
    expect(screenOf).toHaveClass(
      "flex-col",
      "pb-[max(var(--safe-bottom),var(--kb-inset,0px))]"
    )
    const results = scroller(result("Conversation 8"))
    expect(results.parentElement).toBe(screenOf)
    expect(results).toHaveClass("min-h-0", "flex-1")
  })

  it.each([820, 1180])(
    "stays beside the conversation it opened at %ipx",
    (width) => {
      viewport.set(width)
      renderShell()
      fireEvent.click(screen.getByRole("button", { name: P.title }))
      expect(screen.getByText(M.split.emptyConversations)).toBeVisible()
      // At the list's foot there is no bar over the results; a rail stays.
      expect(
        screen.queryAllByRole("navigation", { name: M.tabBar })
      ).toHaveLength(width === 820 ? 0 : 1)

      fireEvent.change(box(), { target: { value: "loader" } })
      fireEvent.click(result("Conversation 7"))
      expect(address()).toBe("/mobile?tab=conversations&search=1&v=conv&id=7")
      expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
      expect(box()).toBeVisible()
      expect(result("Conversation 7")).toHaveAttribute("aria-current", "page")

      // The list again, the conversation still beside it.
      fireEvent.click(screen.getByRole("button", { name: M.back }))
      expect(address()).toBe("/mobile?tab=conversations&v=conv&id=7")
      expect(listHeading()).toBeVisible()
      expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
    }
  )

  it("keeps its words as the width crosses the breaks", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&search=1&v=conv&id=7"
    )
    viewport.set(390)
    renderShell()
    expect(box()).not.toBeVisible()
    fireEvent.change(box(), { target: { value: "loader" } })
    viewport.set(1180)
    expect(box()).toBeVisible()
    expect(box()).toHaveValue("loader")
  })
})

describe("MobileShell, with the status bar down one side", () => {
  const tabs = () => screen.getAllByRole("navigation", { name: M.tabBar })

  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockImplementation(
      function (this: HTMLElement) {
        return this.dataset.safeSide === "right" ? 84 : 0
      }
    )
  })
  afterEach(() => vi.restoreAllMocks())

  it.each([390, 820, 1180])("stands the tabs in the strip at %ipx", (width) => {
    viewport.set(width)
    renderShell()
    expect(tabs()).toHaveLength(1)
    expect(tabs()[0]).toHaveClass("right-0", "w-[var(--safe-right)]")
  })

  it("keeps them there over a conversation, one tap from any tab", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=conversations&v=conv&id=42"
    )
    renderShell()
    expect(screen.getByTestId("conversation-host").dataset.shown).toBe("true")
    expect(tabs()).toHaveLength(1)
    fireEvent.click(screen.getByRole("button", { name: M.tabs.settings }))
    expect(address()).toBe("/mobile?tab=settings")
    expect(
      screen.getByRole("heading", { name: "settings-screen" })
    ).toBeVisible()
  })
})
