import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  toastError: vi.fn(),
  viewerOpen: false,
  hostMounts: 0,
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
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { openInMobileSettings } from "@/lib/mobile-settings-opener"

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
