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
vi.mock("@/contexts/aux-panel-context", () => ({
  useOptionalAuxPanelContext: () => ({
    openTab: (tab: string) => h.calls.push(`aux:${tab}`),
  }),
}))
vi.mock("@/contexts/sidebar-context", () => ({
  useSidebarContext: () => ({
    isOpen: h.drawerOpen,
    toggle: () => h.calls.push("toggle-sidebar"),
  }),
}))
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

/** The wide header's own buttons (the narrow menu is in the DOM too). */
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

describe("ExtensionSessionHeaderActions", () => {
  it("shows the header placements of every active extension's session actions", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    const group = wideButtons()
    // `header` and unplaced ones, by extension id then manifest order: four,
    // so the first two as buttons and the rest in "more".
    expect(actionKeys(group)).toEqual(["acme.jira:sync", "acme.jira:board"])
    // Icon buttons named by the action title.
    const sync = within(group).getByRole("button", { name: "Sync issue" })
    expect(sync).toHaveAttribute("title", "Sync issue")
    await user.click(within(group).getByRole("button", { name: m.moreActions }))
    expect(
      screen
        .getAllByRole("menuitem")
        .map((item) => item.dataset.extensionSessionAction)
    ).toEqual(["acme.jira:report", "acme.sentry:errors"])
    // Wide: buttons; narrow: one menu (CSS picks).
    expect(group).toHaveClass("hidden", "@min-[32rem]:flex")
    expect(
      document.querySelector("[data-extension-session-collapsed]")
    ).toHaveClass("flex", "@min-[32rem]:hidden")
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
      </Intl>
    )
    const group = wideButtons()
    const fromMore = async (name: RegExp) => {
      await user.click(
        within(group).getByRole("button", { name: m.moreActions })
      )
      await user.click(screen.getByRole("menuitem", { name }))
    }

    // No `args`: the conversation and its folder, as decimal strings.
    await user.click(within(group).getByRole("button", { name: "Sync issue" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { conversationId: "42", folderId: "7" },
      })
    )
    // Its own `args` win.
    await fromMore(/^Errors/)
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
    await fromMore(/^Report/)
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
        <DropdownMenu open>
          <DropdownMenuTrigger>more</DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem>Delete</DropdownMenuItem>
            <ExtensionSessionMenuItems
              variant="dropdown"
              conversationId={null}
              folderId={7}
            />
          </DropdownMenuContent>
        </DropdownMenu>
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

  it("keeps at most eight session actions per extension", async () => {
    const many = Array.from({ length: 10 }, (_, index) => ({
      id: `a${index}`,
      title: { en: `Action ${index}` },
      placements: ["header" as const],
      action: { command: `c${index}` },
    }))
    show([extension("acme.many", "Many", many), sentry])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    const collapsed = document.querySelector<HTMLElement>(
      "[data-extension-session-collapsed]"
    )
    if (!collapsed) throw new Error("no collapsed menu")
    await user.click(
      within(collapsed).getByRole("button", { name: m.actionsMenu })
    )
    const keys = screen
      .getAllByRole("menuitem")
      .map((item) => item.dataset.extensionSessionAction)
    expect(keys.filter((key) => key?.startsWith("acme.many:"))).toEqual(
      Array.from({ length: 8 }, (_, index) => `acme.many:a${index}`)
    )
    // Another extension keeps its own.
    expect(keys).toContain("acme.sentry:errors")
  })

  it("folds the header actions into one menu on a narrow header", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    // The narrow form: one menu button with every header action.
    const collapsed = document.querySelector<HTMLElement>(
      "[data-extension-session-collapsed]"
    )
    if (!collapsed) throw new Error("no collapsed menu")
    await user.click(
      within(collapsed).getByRole("button", { name: m.actionsMenu })
    )
    const items = screen.getAllByRole("menuitem")
    expect(items.map((item) => item.dataset.extensionSessionAction)).toEqual([
      "acme.jira:sync",
      "acme.jira:board",
      "acme.jira:report",
      "acme.sentry:errors",
    ])
    // The extension name follows the title in grey.
    expect(within(items[0]).getByText("Jira")).toHaveClass(
      "text-muted-foreground"
    )
    await user.click(items[0])
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "sync",
        args: { conversationId: "42", folderId: "7" },
      })
    )
    view.unmount()

    // On a phone only the menu.
    h.mobile = true
    render(
      <Intl>
        <ExtensionSessionHeaderActions conversationId={42} folderId={7} />
      </Intl>
    )
    expect(
      document.querySelector("[data-extension-session-buttons]")
    ).toBeNull()
    expect(
      screen.getByRole("button", { name: m.actionsMenu })
    ).toBeInTheDocument()
  })
})

describe("ExtensionSessionMenuItems", () => {
  it("adds the menu placements as dropdown items and as context menu items", async () => {
    show([sentry, jira])
    const user = userEvent.setup({ pointerEventsCheck: 0 })
    const view = render(
      <Intl>
        <DropdownMenu open>
          <DropdownMenuTrigger>more</DropdownMenuTrigger>
          <DropdownMenuContent>
            <ExtensionSessionMenuItems
              variant="dropdown"
              conversationId={42}
              folderId={7}
            />
          </DropdownMenuContent>
        </DropdownMenu>
      </Intl>
    )
    // `menu` and unplaced ones.
    const dropdownItems = screen.getAllByRole("menuitem")
    expect(
      dropdownItems.map((item) => item.dataset.extensionSessionAction)
    ).toEqual(["acme.jira:note", "acme.jira:board", "acme.sentry:errors"])
    expect(dropdownItems[0]).toHaveAttribute("data-slot", "dropdown-menu-item")
    await user.click(dropdownItems[0])
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "note",
        args: { conversationId: "42", folderId: "7" },
      })
    )
    view.unmount()

    // The sidebar row's context menu, for a conversation that may not be the
    // current one: a panel opens after the row's conversation does.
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
        <DropdownMenu open>
          <DropdownMenuTrigger>more</DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem>Delete</DropdownMenuItem>
            <ExtensionSessionMenuItems
              variant="dropdown"
              conversationId={42}
              folderId={7}
            />
          </DropdownMenuContent>
        </DropdownMenu>
      </Intl>
    )
    const menu = screen.getByRole("menu")
    const slots = Array.from(menu.children).map((node) =>
      node.getAttribute("data-slot")
    )
    // Codeg's own, a separator, then the extensions'.
    expect(slots).toEqual([
      "dropdown-menu-item",
      "dropdown-menu-separator",
      "dropdown-menu-item",
      "dropdown-menu-item",
      "dropdown-menu-item",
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

  it("adds no separator when no action goes in the menus", () => {
    // Header-only actions: the menus stay as they are.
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
        <DropdownMenu open>
          <DropdownMenuTrigger>more</DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem>Delete</DropdownMenuItem>
            <ExtensionSessionMenuItems
              variant="dropdown"
              conversationId={42}
              folderId={7}
            />
          </DropdownMenuContent>
        </DropdownMenu>
      </Intl>
    )
    expect(screen.getAllByRole("menuitem")).toHaveLength(1)
    expect(screen.queryByRole("separator")).toBeNull()
  })
})
