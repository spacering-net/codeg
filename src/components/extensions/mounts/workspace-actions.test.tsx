import {
  act,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import {
  afterAll,
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  calls: [] as string[],
  routeId: "conversations",
  mobile: false,
  narrow: false,
  aux: { isOpen: false, minWidth: 200 },
  toastError: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/contexts/workbench-route-context", () => {
  const value = () => ({
    routeId: h.routeId,
    isConversations: h.routeId === "conversations",
    setRoute: (id: string) => h.calls.push(`route:${id}`),
    openConversations: () => h.calls.push("route:conversations"),
  })
  return { useWorkbenchRoute: value, useOptionalWorkbenchRoute: value }
})
vi.mock("@/contexts/aux-panel-context", () => {
  const value = () => ({
    isOpen: h.aux.isOpen,
    width: 320,
    minWidth: h.aux.minWidth,
    toggle: () => {},
    openTab: (tab: string) => h.calls.push(`aux:${tab}`),
  })
  return {
    useAuxPanelContext: value,
    useOptionalAuxPanelContext: value,
    useOptionalAuxPanelTabs: value,
  }
})
vi.mock("@/contexts/terminal-context", () => ({
  useTerminalContext: () => ({ isOpen: false, toggle: () => {} }),
}))
vi.mock("@/contexts/sidebar-context", () => {
  const value = () => ({ isOpen: false, toggle: () => {} })
  return {
    useSidebarContext: value,
    useOptionalSidebarContext: value,
    useOptionalSidebarToggle: value,
  }
})
vi.mock("@/components/workbench/workbench-content", () => ({
  WorkbenchRouteChromeActions: () => null,
}))
vi.mock("@/hooks/use-is-active-chat-mode", () => ({
  useIsActiveChatMode: () => false,
}))
vi.mock("@/hooks/use-is-mac", () => ({ useIsMac: () => true }))
vi.mock("@/hooks/use-appearance", () => ({
  useZoomLevel: () => ({ zoomLevel: 100 }),
}))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => h.mobile }))
// macOS: no caption strip beside the cluster.
vi.mock("@/hooks/use-platform", () => ({
  usePlatform: () => ({ isMac: true, isWindows: false, isLinux: false }),
}))

import b3 from "@/i18n/extensions/B3.json"
import u3 from "@/i18n/extensions/U3.json"
import { RightEdgeChrome } from "@/components/layout/right-edge-chrome"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionContributions } from "@/lib/extensions/types.gen"
import type { FolderDetail } from "@/lib/types"
import {
  RIGHT_CHROME_CLUSTER,
  rightChromeClusterWidth,
  rightChromeReserve,
  WINDOW_CAPTION_WIDTH,
} from "@/lib/window-chrome"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  desktopActionLayout,
  ExtensionWorkspaceActions,
  NARROW_DESKTOP,
  SLOT_WIDTH,
  useExtensionWorkspaceActionsAuxOverhang,
  useExtensionWorkspaceActionsAuxOverhangFor,
  useExtensionWorkspaceActionsWidth,
} from "./workspace-actions"

const m = b3.en
const BOARD = "ext:acme.jira:board"
const REPORT = "ext:acme.jira:report"

type WorkspaceActionDeclaration = NonNullable<
  NonNullable<ExtensionContributions["mounts"]>["workspaceActions"]
>[number]

function extension(
  instance: string,
  title: string,
  workspaceActions: WorkspaceActionDeclaration[]
): ExtensionContributions {
  return {
    instance,
    activation: `${instance}-1`,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [
      {
        key: `ext:${instance}:board`,
        panel: {
          id: "board",
          title: { en: "Board" },
          placements: ["workspace", "page"],
          ui: "declarative",
        },
      },
      {
        key: `ext:${instance}:report`,
        panel: {
          id: "report",
          title: { en: "Report" },
          placements: ["page"],
          ui: "declarative",
        },
      },
    ],
    statusBar: [],
    navBadges: [],
    mounts: { workspaceActions },
  }
}

// Ids out of order on purpose: extensions come by id.
const sentry = extension("acme.sentry", "Sentry", [
  {
    id: "errors",
    title: { en: "Errors" },
    icon: "bug",
    action: { command: "errors", args: { scope: "folder" } },
  },
])
const jira = extension("acme.jira", "Jira", [
  { id: "sync", title: { en: "Sync" }, action: { command: "sync" } },
  { id: "board", title: { en: "Board" }, action: { panel: "board" } },
])

const folder = {
  id: 7,
  name: "codeg",
  path: "/work/codeg",
} as unknown as FolderDetail

let backend: MockTransport
const realMatchMedia = window.matchMedia

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function openFolder(open = true) {
  useAppWorkspaceStore.setState(
    open
      ? { activeFolderId: folder.id, allFolders: [folder] }
      : { activeFolderId: null, allFolders: [] }
  )
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B3: m, U3: u3.en } }}
      // The chrome's own labels are not under test.
      onError={() => {}}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function shownKeys(root: ParentNode = document): (string | undefined)[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>("[data-extension-workspace-action]")
  ).map((node) => node.dataset.extensionWorkspaceAction)
}

function width(): number {
  return renderHook(() => useExtensionWorkspaceActionsWidth()).result.current
}

/** The overlay's reach past the aux panel drawn `drawn` px wide. */
function overhang(drawn: number | null): number {
  return renderHook(() => useExtensionWorkspaceActionsAuxOverhangFor(drawn))
    .result.current
}

beforeEach(() => {
  backend = createMockTransport()
  backend.answer("extensions_command_invoke", { kind: "ok", value: null })
  Object.assign(h, {
    calls: [],
    routeId: "conversations",
    mobile: false,
    narrow: false,
    aux: { isOpen: false, minWidth: 200 },
  })
  h.toastError.mockReset()
  window.matchMedia = ((query: string) => ({
    matches: query === NARROW_DESKTOP && h.narrow,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
  openFolder()
})

afterEach(() => {
  resetExtensionsStore()
  openFolder(false)
})

afterAll(() => {
  window.matchMedia = realMatchMedia
})

describe("ExtensionWorkspaceActions", () => {
  it("shows a button per workspace action for the current folder", () => {
    show([sentry, jira])
    render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    // By extension id, then manifest order.
    expect(shownKeys()).toEqual([
      "acme.jira:sync",
      "acme.jira:board",
      "acme.sentry:errors",
    ])
    const sync = screen.getByRole("button", { name: "Sync" })
    expect(sync).toHaveAttribute("title", "Sync")
    // The cluster's own button size.
    expect(sync).toHaveClass("h-6", "w-6")
    expect(screen.queryByRole("button", { name: m.moreActions })).toBeNull()
  })

  it("collapses into one menu when compact", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    render(
      <Intl>
        <ExtensionWorkspaceActions compact />
      </Intl>
    )
    expect(shownKeys()).toEqual([])
    const menu = screen.getByRole("button", { name: m.actionsMenu })
    expect(menu).toHaveAttribute("title", m.actionsMenu)
    await user.click(menu)
    const items = screen.getAllByRole("menuitem")
    expect(items.map((item) => item.dataset.extensionWorkspaceAction)).toEqual([
      "acme.jira:sync",
      "acme.jira:board",
      "acme.sentry:errors",
    ])
    // The extension name in grey after the title.
    expect(within(items[2]).getByText("Sentry")).toHaveClass(
      "text-muted-foreground"
    )
  })

  it("runs the command with the folder id, or opens the panel", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    // No `args`: the folder, as a decimal string.
    await user.click(screen.getByRole("button", { name: "Sync" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { folderId: "7" },
      })
    )
    // Its own `args` win.
    await user.click(screen.getByRole("button", { name: "Errors" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.sentry",
        command: "errors",
        args: { scope: "folder" },
      })
    )
    // A panel offered in the workspace: an aux tab.
    await user.click(screen.getByRole("button", { name: "Board" }))
    expect(h.calls).toEqual(["route:conversations", `aux:${BOARD}`])
    view.unmount()

    // A page-only panel: the extension page.
    h.calls = []
    show([
      extension("acme.jira", "Jira", [
        { id: "report", title: { en: "Report" }, action: { panel: "report" } },
      ]),
    ])
    render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: "Report" }))
    expect(useExtensionsStore.getState().pageTarget).toBe(REPORT)
    expect(h.calls).toEqual(["route:extension"])

    // A panel that is not contributed now: said so, nothing opens.
    h.calls = []
    act(() =>
      show([
        extension("acme.jira", "Jira", [
          { id: "gone", title: { en: "Gone" }, action: { panel: "gone" } },
        ]),
      ])
    )
    await user.click(await screen.findByRole("button", { name: "Gone" }))
    expect(h.toastError).toHaveBeenCalledWith(m.panelUnavailable)
    expect(h.calls).toEqual([])
  })

  it("keeps the desktop chrome's drag region and reserve width when actions are present", () => {
    show([sentry, jira])
    const extra = width()
    const { container, unmount } = render(
      <Intl>
        <RightEdgeChrome />
      </Intl>
    )
    // One slot per button drawn.
    expect(shownKeys(container)).toHaveLength(3)
    expect(extra).toBe(3 * SLOT_WIDTH)
    // The cluster and the columns' reserve grow by the same width.
    expect(rightChromeClusterWidth(100, extra)).toBe(
      RIGHT_CHROME_CLUSTER + extra
    )
    expect(rightChromeClusterWidth(100, 56)).toBe(172)
    expect(rightChromeReserve(false, 100, extra)).toBe(
      rightChromeClusterWidth(100, extra)
    )
    expect(rightChromeReserve(true, 100, extra)).toBe(
      rightChromeClusterWidth(100, extra) + WINDOW_CAPTION_WIDTH
    )
    const cluster = container.firstElementChild as HTMLElement
    expect(cluster.style.width).toBe(`${RIGHT_CHROME_CLUSTER + extra}px`)
    // The empty head still moves the window, ahead of the buttons.
    const drag = container.querySelector("[data-tauri-drag-region]")
    expect(drag).not.toBeNull()
    expect(cluster.firstElementChild).toBe(drag)
    // The extension buttons come first in the button group.
    const group = cluster.lastElementChild as HTMLElement
    expect(
      (group.firstElementChild as HTMLElement).dataset.extensionWorkspaceAction
    ).toBe("acme.jira:sync")
    unmount()

    // No actions: no width, the chrome as it was.
    show([extension("acme.jira", "Jira", [])])
    expect(width()).toBe(0)
    const plain = render(
      <Intl>
        <RightEdgeChrome />
      </Intl>
    )
    expect((plain.container.firstElementChild as HTMLElement).style.width).toBe(
      `${RIGHT_CHROME_CLUSTER}px`
    )
    expect(shownKeys(plain.container)).toEqual([])
  })

  it("renders nothing while extensions are off or without a folder", () => {
    show([sentry, jira], false)
    const off = render(
      <Intl>
        <ExtensionWorkspaceActions />
        <ExtensionWorkspaceActions compact />
      </Intl>
    )
    expect(off.container).toBeEmptyDOMElement()
    expect(width()).toBe(0)
    off.unmount()

    show([sentry, jira])
    openFolder(false)
    const noFolder = render(
      <Intl>
        <ExtensionWorkspaceActions />
        <ExtensionWorkspaceActions compact />
      </Intl>
    )
    expect(noFolder.container).toBeEmptyDOMElement()
    expect(width()).toBe(0)

    // A chat-mode folder is no workspace (its folder chrome is hidden).
    noFolder.unmount()
    useAppWorkspaceStore.setState({
      activeFolderId: 9,
      allFolders: [{ id: 9, kind: "chat" } as unknown as FolderDetail],
    })
    const chat = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(chat.container).toBeEmptyDOMElement()
    expect(width()).toBe(0)

    // Nor any width off the conversations route (the chrome shows the
    // route's own controls there) or on a phone (no desktop chrome).
    openFolder()
    h.routeId = "tasks"
    expect(width()).toBe(0)
    h.routeId = "conversations"
    h.mobile = true
    expect(width()).toBe(0)
  })

  it("collapses the desktop buttons into one menu past the visible count", async () => {
    show([
      sentry,
      extension("acme.jira", "Jira", [
        { id: "a", title: { en: "A" }, action: { command: "a" } },
        { id: "b", title: { en: "B" }, action: { command: "b" } },
        { id: "c", title: { en: "C" }, action: { command: "c" } },
        { id: "d", title: { en: "D" }, action: { command: "d" } },
        // Past the contract's four: left out.
        { id: "e", title: { en: "E" }, action: { command: "e" } },
      ]),
    ])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    // Two buttons and the "more" menu: three slots.
    expect(shownKeys()).toEqual(["acme.jira:a", "acme.jira:b"])
    expect(width()).toBe(3 * SLOT_WIDTH)
    await user.click(screen.getByRole("button", { name: m.moreActions }))
    expect(
      screen
        .getAllByRole("menuitem")
        .map((item) => item.dataset.extensionWorkspaceAction)
    ).toEqual(["acme.jira:c", "acme.jira:d", "acme.sentry:errors"])
    view.unmount()

    // A narrow window: everything in one menu, one slot.
    h.narrow = true
    render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(shownKeys()).toEqual([])
    expect(
      screen.getByRole("button", { name: m.actionsMenu })
    ).toBeInTheDocument()
    expect(width()).toBe(SLOT_WIDTH)
  })

  it("uses only the slots that fit over an open aux panel", () => {
    // Over the aux panel the cluster may not reach past its left edge, and
    // the panel may be drawn as narrow as its minimum (the 116 px built-in
    // cluster on macOS, 28 px a slot).
    show([sentry, jira])
    h.aux = { isOpen: true, minWidth: 200 }
    // (200 - 116) / 28 = 3: every button.
    expect(width()).toBe(3 * SLOT_WIDTH)
    const wide = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(shownKeys()).toHaveLength(3)
    wide.unmount()

    // One slot: one menu.
    h.aux = { isOpen: true, minWidth: 160 }
    expect(width()).toBe(SLOT_WIDTH)
    const one = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(shownKeys()).toEqual([])
    expect(
      screen.getByRole("button", { name: m.actionsMenu })
    ).toBeInTheDocument()
    one.unmount()

    // Not even one (Windows/Linux): still one menu, one slot.
    h.aux = { isOpen: true, minWidth: 130 }
    expect(width()).toBe(SLOT_WIDTH)
    const none = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(shownKeys()).toEqual([])
    expect(
      screen.getByRole("button", { name: m.actionsMenu })
    ).toBeInTheDocument()
    none.unmount()
  })

  it("keeps one menu button over an aux panel too narrow for any slot", async () => {
    // No slot fits: the layout keeps one menu rather than nothing.
    expect(desktopActionLayout(3, false, 0)).toEqual({
      buttons: 0,
      menu: true,
    })
    expect(desktopActionLayout(1, false, 0)).toEqual({
      buttons: 0,
      menu: true,
    })
    expect(desktopActionLayout(0, false, 0)).toEqual({
      buttons: 0,
      menu: false,
    })

    // (130 - 116) / 28 = 0 slots, as on Windows/Linux at their minimum.
    show([sentry, jira])
    h.aux = { isOpen: true, minWidth: 130 }
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(width()).toBe(SLOT_WIDTH)
    // The one button reaches 116 + 28 - 130 = 14 px past the panel drawn at
    // its minimum: the middle column's corner reserves that much. Drawn wider
    // (or closed), it reaches past nothing.
    expect(overhang(130)).toBe(14)
    expect(overhang(140)).toBe(4)
    expect(overhang(320)).toBe(0)
    expect(overhang(null)).toBe(0)
    expect(shownKeys()).toEqual([])
    await user.click(screen.getByRole("button", { name: m.actionsMenu }))
    const items = screen.getAllByRole("menuitem")
    expect(items.map((item) => item.dataset.extensionWorkspaceAction)).toEqual([
      "acme.jira:sync",
      "acme.jira:board",
      "acme.sentry:errors",
    ])
    // Still runs from the menu with the folder id.
    await user.click(items[0])
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { folderId: "7" },
      })
    )
    view.unmount()

    // A single action goes in the menu too (no slot for its own button).
    show([sentry])
    const single = render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(width()).toBe(SLOT_WIDTH)
    expect(shownKeys()).toEqual([])
    expect(
      screen.getByRole("button", { name: m.actionsMenu })
    ).toBeInTheDocument()
    single.unmount()

    // Buttons that fit inside the minimum reach past nothing.
    show([sentry, jira])
    h.aux = { isOpen: true, minWidth: 200 }
    expect(overhang(200)).toBe(0)
    // Outside the workspace shell's provider: nothing.
    expect(
      renderHook(() => useExtensionWorkspaceActionsAuxOverhang()).result.current
    ).toBe(0)

    // The panel closed: the buttons are back.
    h.aux = { isOpen: false, minWidth: 130 }
    expect(width()).toBe(3 * SLOT_WIDTH)
    render(
      <Intl>
        <ExtensionWorkspaceActions />
      </Intl>
    )
    expect(shownKeys()).toHaveLength(3)
  })
})
