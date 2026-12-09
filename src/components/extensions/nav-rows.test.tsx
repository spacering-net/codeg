import { render, renderHook, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const shell = vi.hoisted(() => ({
  routeId: "conversations" as string,
  mobile: false,
  drawerOpen: false,
  calls: [] as string[],
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useWorkbenchRoute: () => ({
    routeId: shell.routeId,
    isConversations: shell.routeId === "conversations",
    setRoute: (id: string) => {
      shell.calls.push(`route:${id}`)
      shell.routeId = id
    },
    openConversations: () => shell.calls.push("route:conversations"),
  }),
}))
vi.mock("@/contexts/sidebar-context", () => ({
  useSidebarContext: () => ({
    isOpen: shell.drawerOpen,
    toggle: () => {
      shell.calls.push("toggle-sidebar")
      shell.drawerOpen = !shell.drawerOpen
    },
  }),
}))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => shell.mobile }))

import fragment from "@/i18n/extensions/U3.json"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type {
  ExtensionContributions,
  NavBadge,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  isExtensionNavItemVisible,
  loadNavItemVisibility,
  saveNavItemVisibility,
  withExtensionNavItem,
} from "@/lib/sidebar-view-mode-storage"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionNavBadge,
  ExtensionNavVisibilityItems,
  ExtensionQuickActionRows,
  useExtensionNavRows,
  useOpenExtensionPage,
  useShownExtensionPage,
} from "./nav-rows"

const m = fragment.en
const NAV_ITEMS_KEY = "workspace:sidebar-nav-items"
const ALPHA = "ext:acme.alpha:board"
const ZETA = "ext:acme.zeta:zeta"

function view(
  instance: string,
  id: string,
  title: string,
  nav: boolean
): PanelView {
  return {
    key: `ext:${instance}:${id}`,
    panel: {
      id,
      title: { en: title },
      icon: "kanban",
      placements: ["workspace", "page"],
      nav: nav ? { badge: true } : null,
      ui: "declarative",
    },
  }
}

function extension(
  instance: string,
  title: string,
  panels: PanelView[],
  navBadges: NavBadge[] = [],
  activation = `${instance}-1`
): ExtensionContributions {
  return {
    instance,
    activation,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels,
    statusBar: [],
    navBadges,
  }
}

// Ids out of order on purpose: the rows come by id.
const zeta = extension(
  "acme.zeta",
  "Zeta",
  [view("acme.zeta", "zeta", "Zeta", true)],
  [{ panel: "zeta", count: 2, tone: "error" }]
)
const alpha = extension(
  "acme.alpha",
  "Linear",
  [
    view("acme.alpha", "side", "Side", false),
    view("acme.alpha", "board", "Board", true),
  ],
  [{ panel: "board", count: 3, tone: "attention" }]
)
const plain = extension("acme.beta", "Beta", [
  view("acme.beta", "only", "Only", false),
])

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={{ extensions: { U3: m } }}>
      {children}
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  localStorage.clear()
  Object.assign(shell, {
    routeId: "conversations",
    mobile: false,
    drawerOpen: false,
    calls: [],
  })
})

afterEach(() => {
  resetExtensionsStore()
})

describe("useExtensionNavRows / ExtensionNavBadge / useOpenExtensionPage", () => {
  it("lists one row per extension with a nav panel, after the built-in rows, by id", () => {
    show([zeta, plain, alpha])
    const { result } = renderHook(() => useExtensionNavRows(), {
      wrapper: Intl,
    })
    // Only nav panels, one per extension, by extension id. (The sidebar and
    // the quick actions menu draw them after their built-in rows.)
    expect(result.current.map((row) => row.key)).toEqual([ALPHA, ZETA])
    expect(result.current[0]).toMatchObject({
      instance: "acme.alpha",
      title: "Board",
      // The extension name follows in grey…
      hint: "Linear",
      icon: "kanban",
      badge: { count: 3, tone: "attention" },
    })
    // …unless it is the panel title.
    expect(result.current[1].hint).toBeNull()
  })

  it("marks the row of the page being shown", () => {
    show([alpha])
    useExtensionsStore.setState({ pageTarget: ALPHA })
    const shown = renderHook(() => useShownExtensionPage())
    // Remembered, but another route is on screen.
    expect(shown.result.current).toBeNull()

    shell.routeId = "extension"
    shown.rerender()
    expect(shown.result.current).toBe(ALPHA)
  })

  it("shows an attention badge in the primary tint and an error badge in red", () => {
    render(
      <Intl>
        <ExtensionNavBadge count={3} tone="attention" className="ml-auto" />
        <ExtensionNavBadge count={1} tone="error" />
      </Intl>
    )
    const attention = screen.getByTitle("3 items need attention")
    expect(attention).toHaveClass("bg-primary/10", "text-primary", "ml-auto")
    expect(within(attention).getByText("3")).toHaveAttribute(
      "aria-hidden",
      "true"
    )
    expect(within(attention).getByText("3 items need attention")).toHaveClass(
      "sr-only"
    )
    const error = screen.getByTitle("1 error")
    expect(error).toHaveClass("bg-destructive/15", "text-destructive")
  })

  it("hides the badge at zero", () => {
    const { container } = render(
      <Intl>
        <ExtensionNavBadge count={0} tone="attention" />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()

    show([
      extension(
        "acme.alpha",
        "Linear",
        [view("acme.alpha", "board", "Board", true)],
        [{ panel: "board", count: 0, tone: "error" }]
      ),
    ])
    const { result } = renderHook(() => useExtensionNavRows(), {
      wrapper: Intl,
    })
    expect(result.current[0].badge).toBeNull()
  })

  it("closes the mobile drawer before opening the page", () => {
    shell.mobile = true
    shell.drawerOpen = true
    const { result } = renderHook(() => useOpenExtensionPage())
    result.current(ALPHA)
    expect(shell.calls).toEqual(["toggle-sidebar", "route:extension"])
    expect(useExtensionsStore.getState().pageTarget).toBe(ALPHA)

    // From the status bar on a phone the drawer is closed: left alone.
    shell.calls = []
    shell.drawerOpen = false
    const again = renderHook(() => useOpenExtensionPage())
    again.result.current(ZETA)
    expect(shell.calls).toEqual(["route:extension"])

    // On a desktop the sidebar stays as it is.
    shell.calls = []
    shell.mobile = false
    shell.drawerOpen = true
    const desktop = renderHook(() => useOpenExtensionPage())
    desktop.result.current(ALPHA)
    expect(shell.calls).toEqual(["route:extension"])
  })

  it("keeps a hidden row's preference while its extension is away", () => {
    localStorage.setItem(
      NAV_ITEMS_KEY,
      JSON.stringify({ harness: false, [ALPHA]: false, "ext:bad": false })
    )
    // Nothing is installed right now; the preference stays all the same.
    const stored = loadNavItemVisibility()
    expect(stored).toEqual({ harness: false, [ALPHA]: false })
    expect(isExtensionNavItemVisible(stored, ALPHA)).toBe(false)

    // Switching a built-in row writes the whole object back: the extension
    // entry survives it.
    saveNavItemVisibility({ ...stored, tasks: false })
    expect(loadNavItemVisibility()).toEqual({
      harness: false,
      tasks: false,
      [ALPHA]: false,
    })

    // Shown again: the entry goes (only what was switched off is kept).
    const shown = withExtensionNavItem(loadNavItemVisibility(), ALPHA, true)
    expect(shown).toEqual({ harness: false, tasks: false })
    expect(isExtensionNavItemVisible(shown, ALPHA)).toBe(true)
  })

  it("keeps the nav visibility preference across a reconnect's snapshot refetch", async () => {
    show([alpha, zeta])
    saveNavItemVisibility(withExtensionNavItem({}, ZETA, false))
    const user = userEvent.setup()
    const onChange = vi.fn()
    const { unmount } = render(
      <Intl>
        <DropdownMenu open>
          <DropdownMenuTrigger>menu</DropdownMenuTrigger>
          <DropdownMenuContent>
            <ExtensionNavVisibilityItems
              visibility={loadNavItemVisibility()}
              onChange={onChange}
            />
          </DropdownMenuContent>
        </DropdownMenu>
      </Intl>
    )
    expect(screen.getByText(m.nav.group)).toBeInTheDocument()
    expect(
      screen.getByRole("menuitemcheckbox", { name: /Board/ })
    ).toBeChecked()
    expect(
      screen.getByRole("menuitemcheckbox", { name: /Zeta/ })
    ).not.toBeChecked()
    await user.click(screen.getByRole("menuitemcheckbox", { name: /Board/ }))
    expect(onChange).toHaveBeenCalledWith(ALPHA, false)
    unmount()

    // Reconnect: emptied, then a fresh snapshot with new activations.
    resetExtensionsStore()
    expect(loadNavItemVisibility()).toEqual({ [ZETA]: false })
    show([
      extension("acme.alpha", "Linear", alpha.panels, [], "acme.alpha-2"),
      extension("acme.zeta", "Zeta", zeta.panels, [], "acme.zeta-2"),
    ])
    expect(isExtensionNavItemVisible(loadNavItemVisibility(), ZETA)).toBe(false)
    expect(isExtensionNavItemVisible(loadNavItemVisibility(), ALPHA)).toBe(true)
  })

  it("lists the same rows in the quick actions menu", async () => {
    show([zeta, alpha])
    const user = userEvent.setup()
    render(
      <Intl>
        <DropdownMenu open>
          <DropdownMenuTrigger>menu</DropdownMenuTrigger>
          <DropdownMenuContent>
            <ExtensionQuickActionRows />
          </DropdownMenuContent>
        </DropdownMenu>
      </Intl>
    )
    const items = screen.getAllByRole("menuitem")
    expect(items.map((item) => item.dataset.extensionNavRow)).toEqual([
      ALPHA,
      ZETA,
    ])
    // Same grey extension name and badges as the sidebar rows.
    expect(within(items[0]).getByText("Linear")).toHaveClass(
      "text-muted-foreground"
    )
    expect(within(items[0]).getByTitle("3 items need attention")).toHaveClass(
      "bg-primary/10"
    )
    expect(within(items[1]).getByTitle("2 errors")).toHaveClass(
      "bg-destructive/15"
    )

    await user.click(items[1])
    expect(shell.calls).toEqual(["route:extension"])
    expect(useExtensionsStore.getState().pageTarget).toBe(ZETA)
  })

  it("lists nothing while the switch is off", () => {
    show([alpha, zeta], false)
    const { result } = renderHook(() => useExtensionNavRows(), {
      wrapper: Intl,
    })
    expect(result.current).toEqual([])
    const { container } = render(
      <Intl>
        <ExtensionQuickActionRows />
        <ExtensionNavVisibilityItems visibility={{}} onChange={() => {}} />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
  })
})
