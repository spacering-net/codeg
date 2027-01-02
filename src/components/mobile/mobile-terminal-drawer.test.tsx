import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, type ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  getHomeDirectory: vi.fn(async () => "/home/me"),
  terminalKill: vi.fn(async () => {}),
  terminalSnapshot: vi.fn(async () => ({
    exists: false,
    alive: false,
    data: "",
    seq: 0,
  })),
}))

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  getHomeDirectory: h.getHomeDirectory,
  getSystemTerminalSettings: vi.fn(async () => ({ default_shell: null })),
  terminalKill: h.terminalKill,
  terminalSnapshot: h.terminalSnapshot,
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    subscribe: async () => () => {},
    onReady: () => () => {},
  }),
  getActiveRemoteConnectionId: () => null,
}))

vi.mock("@/components/terminal/terminal-panel", async () => {
  const { useTerminalContext } = await import("@/contexts/terminal-context")
  return {
    TerminalPanel: () => {
      const { tabs, activeTabId } = useTerminalContext()
      const active = tabs.find((t) => t.id === activeTabId)
      return (
        <div data-testid="terminal-panel" data-cwd={active?.workingDir ?? ""}>
          {tabs.length}
        </div>
      )
    },
  }
})

import { TerminalTabBar } from "@/components/terminal/terminal-tab-bar"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import {
  TerminalProvider,
  useTerminalContext,
} from "@/contexts/terminal-context"
import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
} from "@/contexts/workbench-route-context"
import enMessages from "@/i18n/messages/en.json"
import {
  __resetMobileTerminalHomeCacheForTests,
  resolveMobileTerminalTarget,
} from "@/lib/mobile-terminal-target"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import {
  MobileTerminalButton,
  MobileTerminalDrawer,
} from "./mobile-terminal-drawer"

function Harness() {
  const { tabs, isOpen } = useTerminalContext()
  return (
    <div>
      <MobileTerminalButton />
      <MobileTerminalButton
        workingDir="/work/proj-b"
        folderId={22}
        className="proj-b-btn"
      />
      <span data-testid="tab-count">{tabs.length}</span>
      <span data-testid="drawer-open">{String(isOpen)}</span>
      <MobileTerminalDrawer />
    </div>
  )
}

function renderHarness() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TerminalProvider>
        <MobileUiProvider>
          <Harness />
        </MobileUiProvider>
      </TerminalProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  h.getHomeDirectory.mockClear()
  h.getHomeDirectory.mockResolvedValue("/home/me")
  h.terminalKill.mockClear()
  __resetMobileTerminalHomeCacheForTests()
  resetAppWorkspaceStore()
  sessionStorage.clear()
  localStorage.clear()
  window.name = ""
})

describe("resolveMobileTerminalTarget", () => {
  it("follows active regular project -> recent regular project -> host $HOME", async () => {
    // 1. No regular folders (even if chat/personal hidden folders exist) -> $HOME
    useAppWorkspaceStore.setState({
      activeFolderId: 99,
      folders: [
        { id: 98, name: "pa", path: "/internal/pa", kind: "personal" },
      ] as never,
      allFolders: [
        { id: 98, name: "pa", path: "/internal/pa", kind: "personal" },
        { id: 99, name: "chat", path: "/internal/chat", kind: "chat" },
      ] as never,
      conversations: [],
    })
    expect(await resolveMobileTerminalTarget()).toEqual({
      folderId: 0,
      workingDir: "/home/me",
    })
    expect(h.getHomeDirectory).toHaveBeenCalledTimes(1)

    // 2. No active regular folder, picks latest conversation's regular folder
    useAppWorkspaceStore.setState({
      activeFolderId: 99,
      folders: [
        { id: 10, name: "older", path: "/work/older", kind: "regular" },
        { id: 20, name: "newer", path: "/work/newer", kind: "regular" },
      ] as never,
      allFolders: [
        { id: 10, name: "older", path: "/work/older", kind: "regular" },
        { id: 20, name: "newer", path: "/work/newer", kind: "regular" },
        { id: 99, name: "chat", path: "/internal/chat", kind: "chat" },
      ] as never,
      conversations: [
        { id: 1, folder_id: 10, updated_at: "2026-12-29T10:00:00Z" },
        { id: 2, folder_id: 20, updated_at: "2026-12-30T10:00:00Z" },
      ] as never,
    })
    expect(await resolveMobileTerminalTarget()).toEqual({
      folderId: 20,
      workingDir: "/work/newer",
    })

    // 3. Active regular project folder wins
    useAppWorkspaceStore.setState({ activeFolderId: 10 })
    expect(await resolveMobileTerminalTarget()).toEqual({
      folderId: 10,
      workingDir: "/work/older",
    })
  })
})

describe("MobileTerminalDrawer", () => {
  it("opens in $HOME fallback, keeps PTY alive on close/back, and avoids --kb-inset", async () => {
    const { container } = renderHarness()
    const triggers = screen.getAllByRole("button", { name: "Terminal" })
    fireEvent.click(triggers[0]!)

    const panel = await screen.findByTestId("terminal-panel")
    expect(panel).toHaveAttribute("data-cwd", "/home/me")
    expect(screen.getByTestId("tab-count")).toHaveTextContent("1")

    const popup = document.querySelector("[data-mobile-terminal-drawer]")
    expect(popup).toBeTruthy()
    expect(container.contains(popup)).toBe(false)
    expect(document.body.contains(popup)).toBe(true)
    expect(popup?.className ?? "").not.toContain("--kb-inset")

    // Dismissing via Android back (popstate) closes the drawer without killing PTY
    act(() => {
      window.history.replaceState({}, "")
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    await waitFor(() =>
      expect(screen.getByTestId("drawer-open")).toHaveTextContent("false")
    )
    expect(screen.getByTestId("tab-count")).toHaveTextContent("1")
    expect(h.terminalKill).not.toHaveBeenCalled()

    // Reopening reuses the live tab rather than spawning a second one
    fireEvent.click(screen.getAllByRole("button", { name: "Terminal" })[0]!)
    expect(await screen.findByTestId("terminal-panel")).toHaveAttribute(
      "data-cwd",
      "/home/me"
    )
    expect(screen.getByTestId("tab-count")).toHaveTextContent("1")

    // Closing via the header X button also keeps the PTY alive
    fireEvent.click(screen.getByRole("button", { name: "Close" }))
    await waitFor(() =>
      expect(screen.getByTestId("drawer-open")).toHaveTextContent("false")
    )
    expect(h.terminalKill).not.toHaveBeenCalled()

    // Conversation top-bar button with explicit workingDir creates/switches to that project's tab
    fireEvent.click(screen.getAllByRole("button", { name: "Terminal" })[1]!)
    expect(await screen.findByTestId("terminal-panel")).toHaveAttribute(
      "data-cwd",
      "/work/proj-b"
    )
    expect(screen.getByTestId("tab-count")).toHaveTextContent("2")
  })
})

describe("a terminal's directory", () => {
  let terminal: ReturnType<typeof useTerminalContext>
  function Probe() {
    const value = useTerminalContext()
    useEffect(() => {
      terminal = value
    })
    return null
  }
  const dirs = () => terminal.tabs.map((tab) => tab.workingDir)

  function renderWith(ui: ReactNode) {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TerminalProvider>
          <MobileUiProvider>
            {ui}
            <Probe />
          </MobileUiProvider>
        </TerminalProvider>
      </NextIntlClientProvider>
    )
  }

  it("opens on the terminal shown last when it is in the directory asked for", async () => {
    renderWith(<MobileTerminalButton workingDir="/work/a" folderId={1} />)
    await act(async () => {
      await terminal.createTerminalInDirectory("/work/a")
      await terminal.createTerminalInDirectory("/work/a")
      await terminal.createTerminalInDirectory("/work/b")
    })
    const [first, second] = terminal.tabs
    act(() => {
      terminal.switchTerminal(second!.id)
      terminal.setOpen(false)
    })
    const button = screen.getByRole("button", { name: "Terminal" })
    fireEvent.click(button)
    expect(terminal.isOpen).toBe(true)
    expect(terminal.activeTabId).toBe(second!.id)

    // Another directory's shown last: the first one there.
    act(() => terminal.switchTerminal(terminal.tabs[2]!.id))
    fireEvent.click(button)
    expect(terminal.activeTabId).toBe(first!.id)
    expect(terminal.tabs).toHaveLength(3)
  })

  it("adds one in a chat's own folder while it is on screen, else in a known project", async () => {
    const folders = [
      { id: 10, name: "proj", path: "/work/proj", kind: "regular" },
    ]
    useAppWorkspaceStore.setState({
      activeFolderId: 99,
      folders: folders as never,
      allFolders: [
        ...folders,
        { id: 99, name: "chat", path: "/chats/99", kind: "chat" },
      ] as never,
      conversations: [],
    })
    let setRoute: (id: "away") => void
    function Away() {
      const route = useWorkbenchRoute()
      useEffect(() => {
        setRoute = route.setRoute
      })
      return null
    }
    const { container } = renderWith(
      <WorkbenchRouteProvider keepHome={false}>
        <TerminalTabBar />
        <Away />
      </WorkbenchRouteProvider>
    )
    const add = container.querySelector("svg.lucide-plus")!.closest("button")!
    fireEvent.click(add)
    await waitFor(() => expect(dirs()).toEqual(["/chats/99"]))

    // Back at a tab's root: the chat's folder is still the active one.
    act(() => setRoute("away"))
    fireEvent.click(add)
    await waitFor(() => expect(dirs()).toEqual(["/chats/99", "/work/proj"]))
  })
})
