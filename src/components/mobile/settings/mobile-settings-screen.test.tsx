import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  openPage: vi.fn(),
  setFolderDialogOpen: vi.fn(),
  setCloneOpen: vi.fn(),
  hidden: false,
  handleProjectBoot: vi.fn(),
  rows: [] as unknown[],
  nothing: () => null,
  relayed: false,
  remoteAccess: true,
}))

vi.mock("./mobile-srn-account-card", () => ({
  MobileSrnAccountCard: () => <div data-testid="account" />,
}))
vi.mock("@/components/layout/status-bar-stats", () => ({
  StatusBarStats: () => <span data-testid="stats" />,
}))
vi.mock("@/components/layout/status-bar-tasks", () => ({
  StatusBarTasks: h.nothing,
}))
vi.mock("@/components/layout/status-bar-update", () => ({
  StatusBarUpdate: h.nothing,
}))
vi.mock("@/components/layout/status-bar-mcp", () => ({
  StatusBarMcp: () => <span data-testid="mcp" />,
}))
vi.mock("@/components/layout/status-bar-remote-access", () => ({
  StatusBarRemoteAccess: () => <span data-testid="remote-access" />,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => h.relayed,
  isReachedThroughRelay: () => h.relayed,
}))
vi.mock("@/lib/remote-access/use-remote-access", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/lib/remote-access/use-remote-access")
  >()),
  hasRemoteAccessUi: () => h.remoteAccess,
}))
vi.mock("@/components/layout/status-bar-alerts", () => ({
  StatusBarAlerts: () => <span data-testid="alerts" />,
}))
vi.mock("@/components/layout/command-dropdown", () => ({
  CommandDropdown: () => <span data-testid="commands" />,
}))
vi.mock("@/components/extensions/status-bar-items", () => ({
  StatusBarExtensions: h.nothing,
}))
vi.mock("@/components/extensions/nav-rows", () => ({
  useExtensionNavRows: () => h.rows,
  useOpenExtensionPage: () => h.openPage,
  ExtensionNavBadge: ({ count }: { count: number }) => <span>{count}</span>,
}))
vi.mock("@/components/extensions/extension-icon", () => ({
  ExtensionIcon: h.nothing,
}))
vi.mock("@/components/layout/quick-actions-menu", () => ({
  useQuickActions: () => ({
    setFolderDialogOpen: h.setFolderDialogOpen,
    setCloneOpen: h.setCloneOpen,
    handleProjectBoot: h.handleProjectBoot,
  }),
  QuickActionsDialogs: h.nothing,
}))
vi.mock("@/contexts/harness-view-context", () => ({
  useHarnessView: () => ({ updatesCount: 0 }),
}))
vi.mock("@/contexts/automations-view-context", () => ({
  useAutomationsView: () => ({ unseenFailures: 2 }),
}))
vi.mock("@/components/ui/overlay-host-hidden", () => ({
  useOverlayHostHidden: () => h.hidden,
}))

import enMessages from "@/i18n/messages/en.json"

import { MobileLayoutProvider, type MobileLayout } from "../mobile-layout"
import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileSettingsScreen } from "./mobile-settings-screen"

const M = enMessages.Mobile.me
const NAV = enMessages.SettingsShell.nav

function renderMe(layout: MobileLayout = "compact") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileLayoutProvider layout={layout}>
        <MobileNavigatorProvider>
          <MobileSettingsScreen />
        </MobileNavigatorProvider>
      </MobileLayoutProvider>
    </NextIntlClientProvider>
  )
}

/** The rows of the group titled `title`. */
function groupRows(title: string): string[] {
  const group = screen.getByRole("heading", { name: title }).parentElement!
  const rows = within(group).getAllByRole("button")
  return rows.map((row) => row.textContent ?? "")
}

beforeEach(() => {
  vi.clearAllMocks()
  h.rows = []
  h.hidden = false
  h.relayed = false
  h.remoteAccess = true
  window.history.replaceState(null, "", "/mobile?tab=settings")
})

describe("MobileSettingsScreen", () => {
  it("pushes the workbench's pages", () => {
    renderMe()
    fireEvent.click(
      screen.getByRole("button", { name: enMessages.Folder.sidebar.forge })
    )
    expect(window.location.search).toBe("?tab=settings&v=page&route=forge")
    window.history.replaceState(null, "", "/mobile?tab=settings")
    fireEvent.click(screen.getByRole("button", { name: /Automations/ }))
    expect(window.location.search).toBe(
      "?tab=settings&v=page&route=automations"
    )
  })

  it("names the computer and switches to another inside the mobile app", async () => {
    const w = window as unknown as Record<string, unknown>
    w.__CODEG_MOBILE__ = { shell: 1, platform: "ios", version: "2.0.0" }
    const fetchMock = vi
      .spyOn(globalThis, "fetch")
      .mockImplementation(async (input) =>
        String(input).endsWith("/v1/info")
          ? new Response(
              JSON.stringify({
                contract: 1,
                app: { version: "2.0.0", platform: "ios" },
                host: { id: "h1", name: "Studio" },
                route: "direct",
                features: ["switcher"],
              })
            )
          : new Response(null, { status: 204 })
      )
    try {
      renderMe()
      expect(await screen.findByText("Studio")).toBeTruthy()
      expect(screen.queryByText(M.comingSoon)).toBeNull()
      fireEvent.click(
        screen.getByRole("button", { name: new RegExp(M.switchMachine) })
      )
      expect(fetchMock).toHaveBeenCalledWith(
        "/__codeg_native/v1/switcher",
        expect.objectContaining({ method: "POST" })
      )
    } finally {
      delete w.__CODEG_MOBILE__
      fetchMock.mockRestore()
    }
  })

  it("lists the extensions' pages only when there are any", () => {
    const { unmount } = renderMe()
    expect(screen.queryByText(M.extensions)).toBeNull()
    unmount()
    h.rows = [
      {
        key: "ext:board",
        instance: "ext",
        title: "Deploy board",
        hint: null,
        extension: {},
        icon: null,
        badge: { count: 3, tone: "info" },
      },
    ]
    renderMe()
    fireEvent.click(screen.getByRole("button", { name: /Deploy board/ }))
    expect(h.openPage).toHaveBeenCalledWith("ext:board")
  })

  it("opens the project dialogs", () => {
    renderMe()
    fireEvent.click(
      screen.getByRole("button", {
        name: enMessages.Folder.folderNameDropdown.openFolder,
      })
    )
    expect(h.setFolderDialogOpen).toHaveBeenCalledWith(true)
    fireEvent.click(
      screen.getByRole("button", {
        name: enMessages.Folder.folderNameDropdown.cloneRepository,
      })
    )
    expect(h.setCloneOpen).toHaveBeenCalledWith(true)
  })

  it("lists the groups in order, with no way to the desktop layout", () => {
    renderMe()
    const titles = screen.getAllByRole("heading", { level: 2 })
    expect(titles.map((title) => title.textContent)).toEqual([
      M.machine,
      M.agentsModels,
      M.workbench,
      M.status,
      M.projects,
      M.preferences,
      M.system,
    ])
    expect(screen.queryByRole("button", { name: /desktop/i })).toBeNull()
    expect(
      screen.queryByRole("button", { name: enMessages.SettingsShell.title })
    ).toBeNull()
  })

  it("lists every Settings page but the keyboard shortcuts", () => {
    renderMe()
    expect(groupRows(M.agentsModels)).toEqual([
      NAV.agents,
      NAV.model_providers,
      NAV.collaboration,
      NAV.quick_messages,
      NAV.chat_channels,
    ])
    expect(groupRows(M.preferences)).toEqual([
      NAV.appearance,
      NAV.general,
      NAV.version_control,
      NAV.browser,
      NAV.computer_use,
      NAV.voice,
    ])
    expect(groupRows(M.system)).toEqual([
      NAV.remote_access,
      NAV.system,
      NAV.logs,
    ])
    expect(screen.queryByRole("button", { name: NAV.shortcuts })).toBeNull()
  })

  it("leaves Remote access out where this window does not list it", () => {
    h.remoteAccess = false
    renderMe()
    expect(groupRows(M.system)).toEqual([NAV.system, NAV.logs])
  })

  it("pushes a Settings page", () => {
    renderMe()
    fireEvent.click(screen.getByRole("button", { name: NAV.agents }))
    expect(window.location.search).toBe("?tab=settings&v=settings&s=agents")
    window.history.replaceState(null, "", "/mobile?tab=settings")
    fireEvent.click(screen.getByRole("button", { name: NAV.logs }))
    expect(window.location.search).toBe("?tab=settings&v=settings&s=logs")
  })

  it("marks the Settings page open beside the list", () => {
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=settings&v=settings&s=general"
    )
    renderMe("wide")
    expect(
      screen.getByRole("button", { name: NAV.general, current: "page" })
    ).toBeTruthy()
    const appearance = screen.getByRole("button", { name: NAV.appearance })
    expect(appearance.getAttribute("aria-current")).toBeNull()
  })

  it("shows the account and the status items", () => {
    renderMe()
    expect(screen.getByTestId("account")).toBeTruthy()
    expect(screen.getByTestId("mcp")).toBeTruthy()
    expect(screen.getByTestId("alerts")).toBeTruthy()
    expect(screen.getByTestId("remote-access")).toBeTruthy()
    expect(screen.getByText(M.thisMachine)).toBeTruthy()
  })

  it("splits the status items as the desktop bar's two ends do", () => {
    renderMe()
    const stats = screen.getByTestId("stats").parentElement!
    const services = screen.getByTestId("mcp").parentElement!
    expect(stats).not.toBe(services)
    expect(stats.childElementCount).toBe(1)
    for (const id of ["commands", "remote-access", "alerts"])
      expect(services.contains(screen.getByTestId(id))).toBe(true)
  })

  it("shows the account inside the relay Shell too", () => {
    h.relayed = true
    renderMe()
    expect(screen.getByTestId("account")).toBeTruthy()
    expect(screen.getByTestId("mcp")).toBeTruthy()
  })

  it("lets go of its menus and dialogs while it is hidden", () => {
    h.hidden = true
    renderMe()
    // The account's card stays, so that it is there at once when back.
    expect(screen.getByTestId("account")).toBeTruthy()
    expect(screen.queryByTestId("mcp")).toBeNull()
    expect(screen.queryByTestId("commands")).toBeNull()
    expect(h.setFolderDialogOpen).toHaveBeenCalledWith(false)
    expect(h.setCloneOpen).toHaveBeenCalledWith(false)
  })
})
