import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  calls: [] as string[],
  mobile: false,
  drawerOpen: false,
  toastError: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/contexts/workbench-route-context", () => {
  const value = {
    routeId: "conversations",
    isConversations: true,
    setRoute: (id: string) => h.calls.push(`route:${id}`),
    openConversations: () => h.calls.push("route:conversations"),
  }
  return {
    useWorkbenchRoute: () => value,
    useOptionalWorkbenchRoute: () => value,
  }
})
vi.mock("@/contexts/aux-panel-context", () => {
  const value = () => ({
    openTab: (tab: string) => h.calls.push(`aux:${tab}`),
  })
  return { useOptionalAuxPanelContext: value, useOptionalAuxPanelTabs: value }
})
vi.mock("@/contexts/sidebar-context", () => {
  const value = () => ({
    isOpen: h.drawerOpen,
    toggle: () => h.calls.push("toggle-sidebar"),
  })
  return {
    useSidebarContext: value,
    useOptionalSidebarContext: value,
    useOptionalSidebarToggle: value,
  }
})
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => h.mobile }))

import b3 from "@/i18n/extensions/B3.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionContributions } from "@/lib/extensions/types.gen"
import type { FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionSessionHeaderActions,
  ExtensionSessionMenuItems,
  type SessionActionDeclaration,
} from "./session-actions"

const m = b3.en
const BOARD = "ext:acme.jira:board"
const REPORT = "ext:acme.jira:report"

function extension(
  instance: string,
  title: string,
  sessionActions: SessionActionDeclaration[]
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
    mounts: { sessionActions },
  }
}

// Ids out of order on purpose: extensions come by id.
const sentry = extension("acme.sentry", "Sentry", [
  {
    id: "errors",
    title: { en: "Errors" },
    icon: "bug",
    placements: ["header", "menu"],
    action: { command: "errors", args: { scope: "session" } },
  },
])
const jira = extension("acme.jira", "Jira", [
  {
    id: "sync",
    title: { en: "Sync issue" },
    icon: "refresh-cw",
    placements: ["header"],
    action: { command: "sync" },
  },
  {
    id: "note",
    title: { en: "Add note" },
    placements: ["menu"],
    action: { command: "note" },
  },
  // No placements: both.
  { id: "board", title: { en: "Open board" }, action: { panel: "board" } },
  {
    id: "report",
    title: { en: "Report" },
    placements: ["header"],
    action: { panel: "report" },
  },
])

let backend: MockTransport

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B3: m, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function actionKeys(root: HTMLElement): (string | undefined)[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>("[data-extension-session-action]")
  ).map((node) => node.dataset.extensionSessionAction)
}

/** The wide header's own buttons. */
function wideButtons(): HTMLElement {
  const group = document.querySelector<HTMLElement>(
    "[data-extension-session-buttons]"
  )
  if (!group) throw new Error("no header buttons")
  return group
}

beforeEach(() => {
  backend = createMockTransport()
  backend.answer("extensions_command_invoke", { kind: "ok", value: null })
  Object.assign(h, { calls: [], mobile: false, drawerOpen: false })
  loadFolders()
  h.toastError.mockReset()
})

afterEach(() => {
  resetExtensionsStore()
  useAppWorkspaceStore.setState({ allFolders: [] })
})

/** The conversations' folders: workspaces (an aux tab may show there). */
function loadFolders(extra: FolderDetail[] = []) {
  useAppWorkspaceStore.setState({
    allFolders: [
      { id: 7, kind: "regular" } as unknown as FolderDetail,
      { id: 8, kind: "regular" } as unknown as FolderDetail,
      ...extra,
    ],
  })
}

/** The header's "more" menu, open, with Codeg's own "Delete" first. */
function MoreMenu({
  conversationId = 42,
  folderId = 7,
  onOpenConversation,
}: {
  conversationId?: number | null
  folderId?: number | null
  onOpenConversation?: () => void
}) {
  return (
    // Not modal: a modal menu hides the rest of the page from the
    // accessibility tree (and from `getByRole`).
    <DropdownMenu open modal={false}>
      <DropdownMenuTrigger>more</DropdownMenuTrigger>
      <DropdownMenuContent>
        <DropdownMenuItem>Delete</DropdownMenuItem>
        <ExtensionSessionMenuItems
          variant="dropdown"
          conversationId={conversationId}
          folderId={folderId}
          onOpenConversation={onOpenConversation}
        />
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function extensionItems(): (string | undefined)[] {
  return screen
    .getAllByRole("menuitem")
    .map((item) => item.dataset.extensionSessionAction)
    .filter((key) => key !== undefined)
}

describe("ExtensionSessionHeaderActions", () => {
  it("shows the header placements of every active extension's session actions", () => {
    show([sentry, jira])
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    const group = wideButtons()
    // `header` and unplaced ones, by extension id then manifest order; the
    // first three as buttons (all of them are in "more").
    expect(actionKeys(group)).toEqual([
      "acme.jira:sync",
      "acme.jira:board",
      "acme.jira:report",
    ])
    // Icon buttons named by the action title.
    const sync = within(group).getByRole("button", { name: "Sync issue" })
    expect(sync).toHaveAttribute("title", "Sync issue")
    // Only a wide header shows them (CSS container query on the row).
    expect(group).toHaveClass("hidden", "@min-[32rem]:flex")
  })

  it("runs the command with the conversation id, or opens the panel with it", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const focusTab = () => h.calls.push("focus-tab")
    render(
      <Intl>
        <ExtensionSessionHeaderActions
          conversationId={42}
          folderId={7}
          onOpenConversation={focusTab}
        />
        <MoreMenu onOpenConversation={focusTab} />
      </Intl>
    )
    const group = wideButtons()

    // No `args`: the conversation and its folder, as decimal strings.
    await user.click(within(group).getByRole("button", { name: "Sync issue" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { conversationId: "42", folderId: "7" },
      })
    )
    // Its own `args` win (from the "more" menu: past the three buttons).
    await user.click(screen.getByRole("menuitem", { name: /^Errors/ }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.sentry",
        command: "errors",
        args: { scope: "session" },
      })
    )
    // A command opens nothing.
    expect(h.calls).toEqual([])

    // A panel offered in the workspace: an aux tab, on the conversations,
    // after the header's conversation is made the current one.
    await user.click(within(group).getByRole("button", { name: "Open board" }))
    expect(h.calls).toEqual([
      "focus-tab",
      "route:conversations",
      `aux:${BOARD}`,
    ])

    // A page-only panel: the extension page.
    h.calls = []
    await user.click(within(group).getByRole("button", { name: "Report" }))
    expect(useExtensionsStore.getState().pageTarget).toBe(REPORT)
    expect(h.calls).toEqual(["focus-tab", "route:extension"])
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("opens a workspace panel as the page for a chat-mode conversation", async () => {
    // Chat mode shows only Session Details in the aux panel.
    loadFolders([{ id: 9, kind: "chat" } as unknown as FolderDetail])
    show([jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={9} />
      </Intl>
    )
    await user.click(
      within(wideButtons()).getByRole("button", { name: "Open board" })
    )
    expect(useExtensionsStore.getState().pageTarget).toBe(BOARD)
    expect(h.calls).toEqual(["route:extension"])
  })

  it("shows nothing for a draft without a conversation", () => {
    show([sentry, jira])
    const { container } = render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={null} folderId={7} />
        <MoreMenu conversationId={null} />
      </Intl>
    )
    expect(
      container.querySelector("[data-extension-session-action]")
    ).toBeNull()
    expect(screen.getAllByRole("menuitem")).toHaveLength(1)
    expect(screen.queryByRole("separator")).toBeNull()
  })

  it("renders nothing while extensions are off", () => {
    show([sentry, jira], false)
    const { container } = render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
        <ExtensionSessionMenuItems
          variant="dropdown"
          conversationId={42}
          folderId={7}
        />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
  })

  it("keeps at most eight session actions per extension", () => {
    const many = Array.from({ length: 10 }, (_, index) => ({
      id: `a${index}`,
      title: { en: `Action ${index}` },
      placements: ["header" as const],
      action: { command: `c${index}` },
    }))
    show([extension("acme.many", "Many", many), sentry])
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
        <MoreMenu />
      </Intl>
    )
    // Three buttons in the header…
    expect(actionKeys(wideButtons())).toHaveLength(3)
    // …and the eight the extension may have in "more".
    const keys = extensionItems()
    expect(keys.filter((key) => key?.startsWith("acme.many:"))).toEqual(
      Array.from({ length: 8 }, (_, index) => `acme.many:a${index}`)
    )
    // Another extension keeps its own.
    expect(keys).toContain("acme.sentry:errors")
  })

  it("leaves the header actions to the more menu on a narrow header or a phone", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    render(
      <Intl>
        <MoreMenu />
      </Intl>
    )
    // "More" lists every action, header-only ones included, so a header too
    // narrow for the buttons (they are `display: none` there) loses none.
    expect(extensionItems()).toEqual([
      "acme.jira:sync",
      "acme.jira:note",
      "acme.jira:board",
      "acme.jira:report",
      "acme.sentry:errors",
    ])
    // The extension name follows the title in grey.
    const sync = screen.getByRole("menuitem", { name: /^Sync issue/ })
    expect(within(sync).getByText("Jira")).toHaveClass("text-muted-foreground")
    await user.click(sync)
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { conversationId: "42", folderId: "7" },
      })
    )

    // On a phone the header has no extension buttons at all.
    h.mobile = true
    const { container } = render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
  })
})

describe("ExtensionSessionMenuItems", () => {
  it("adds the menu placements as dropdown items and as context menu items", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <MoreMenu />
      </Intl>
    )
    // The header's "more": every action (it is the header's overflow too).
    expect(extensionItems()).toEqual([
      "acme.jira:sync",
      "acme.jira:note",
      "acme.jira:board",
      "acme.jira:report",
      "acme.sentry:errors",
    ])
    const note = screen.getByRole("menuitem", { name: /^Add note/ })
    expect(note).toHaveAttribute("data-slot", "dropdown-menu-item")
    await user.click(note)
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "note",
        args: { conversationId: "42", folderId: "7" },
      })
    )
    view.unmount()

    // The sidebar row's context menu, for a conversation that may not be the
    // current one: `menu` and unplaced ones; a panel opens after the row's
    // conversation does.
    const openRow = vi.fn(() => h.calls.push("open-row"))
    render(
      <Intl>
        <ContextMenu>
          <ContextMenuTrigger>row</ContextMenuTrigger>
          <ContextMenuContent>
            <ExtensionSessionMenuItems
              variant="context"
              conversationId={43}
              folderId={8}
              onOpenConversation={openRow}
            />
          </ContextMenuContent>
        </ContextMenu>
      </Intl>
    )
    fireEvent.contextMenu(screen.getByText("row"))
    const contextItems = await screen.findAllByRole("menuitem")
    expect(
      contextItems.map((item) => item.dataset.extensionSessionAction)
    ).toEqual(["acme.jira:note", "acme.jira:board", "acme.sentry:errors"])
    expect(contextItems[0]).toHaveAttribute("data-slot", "context-menu-item")
    await user.click(contextItems[0])
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "note",
        args: { conversationId: "43", folderId: "8" },
      })
    )
    // A command needs no tab.
    expect(openRow).not.toHaveBeenCalled()

    fireEvent.contextMenu(screen.getByText("row"))
    await user.click(
      (await screen.findAllByRole("menuitem")).find(
        (item) => item.dataset.extensionSessionAction === "acme.jira:board"
      ) as HTMLElement
    )
    expect(h.calls).toEqual(["open-row", "route:conversations", `aux:${BOARD}`])
  })

  it("separates the extension items from Codeg's own", () => {
    show([sentry, jira])
    const view = render(
      <Intl>
        <MoreMenu />
      </Intl>
    )
    const slots = Array.from(screen.getByRole("menu").children).map((node) =>
      node.getAttribute("data-slot")
    )
    // Codeg's own, a separator, then the extensions'.
    expect(slots).toEqual([
      "dropdown-menu-item",
      "dropdown-menu-separator",
      ...Array.from({ length: 5 }, () => "dropdown-menu-item"),
    ])
    view.unmount()

    // The sidebar's context menu: the same, before its last separator and
    // "Delete".
    render(
      <Intl>
        <ContextMenu>
          <ContextMenuTrigger>row</ContextMenuTrigger>
          <ContextMenuContent>
            <ContextMenuItem>Rename</ContextMenuItem>
            <ExtensionSessionMenuItems
              variant="context"
              conversationId={42}
              folderId={7}
            />
            <ContextMenuSeparator />
            <ContextMenuItem>Delete</ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      </Intl>
    )
    fireEvent.contextMenu(screen.getByText("row"))
    expect(
      Array.from(screen.getByRole("menu").children).map((node) =>
        node.getAttribute("data-slot")
      )
    ).toEqual([
      "context-menu-item",
      "context-menu-separator",
      "context-menu-item",
      "context-menu-item",
      "context-menu-item",
      "context-menu-separator",
      "context-menu-item",
    ])
  })

  it("adds no separator when no action goes in the context menu", () => {
    // Header-only actions: the row's context menu stays as it is.
    show([
      extension("acme.only", "Only", [
        {
          id: "sync",
          title: { en: "Sync" },
          placements: ["header"],
          action: { command: "sync" },
        },
      ]),
    ])
    render(
      <Intl>
        <ContextMenu>
          <ContextMenuTrigger>row</ContextMenuTrigger>
          <ContextMenuContent>
            <ContextMenuItem>Delete</ContextMenuItem>
            <ExtensionSessionMenuItems
              variant="context"
              conversationId={42}
              folderId={7}
            />
          </ContextMenuContent>
        </ContextMenu>
      </Intl>
    )
    fireEvent.contextMenu(screen.getByText("row"))
    expect(screen.getAllByRole("menuitem")).toHaveLength(1)
    expect(screen.queryByRole("separator")).toBeNull()
  })
})
