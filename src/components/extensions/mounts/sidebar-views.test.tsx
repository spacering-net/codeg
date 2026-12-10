import { act, render, renderHook, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/components/extensions/panel-context", () => ({
  useExtensionPanelContext: () => ({ folderId: "7", conversationId: "42" }),
  ExtensionPanelShownProvider: ({
    shown,
    children,
  }: {
    shown: boolean
    children: ReactNode
  }) => <div data-panel-shown={String(shown)}>{children}</div>,
}))
// The panel itself is the host's business: which panel the view asks for,
// where, and with what context is what matters here.
vi.mock("@/components/extensions/panel-host", () => ({
  ExtensionPanelHost: ({
    panelKey,
    placement,
    context,
  }: {
    panelKey: string
    placement: string
    context: unknown
  }) => (
    <div
      data-testid="panel"
      data-panel-key={panelKey}
      data-placement={placement}
      data-context={JSON.stringify(context)}
    />
  ),
}))

import b4 from "@/i18n/extensions/B4.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type {
  ExtensionContributions,
  PanelView,
  SidebarViewContribution,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionSidebarView,
  ExtensionSidebarViewItems,
  resetExtensionSidebarViewChoice,
  useActiveExtensionSidebarView,
} from "./sidebar-views"

const VIEW_KEY = "workspace:sidebar-extension-view"
const ERRORS_VIEW = "ext:acme.sentry:errors"
const ERRORS_PANEL = "ext:acme.sentry:errors-panel"

function panel(instance: string, id: string): PanelView {
  return {
    key: `ext:${instance}:${id}`,
    panel: {
      id,
      title: { en: id },
      icon: "kanban",
      // Shown only as a sidebar view: no placement of its own.
      placements: [],
      nav: null,
      ui: "declarative",
    },
  }
}

function extension(
  instance: string,
  title: string,
  views: SidebarViewContribution[],
  panels: PanelView[],
  activation = `${instance}-1`
): ExtensionContributions {
  const base: ExtensionContributions = {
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
    navBadges: [],
  }
  // `mounts` is the phase-two field of the snapshot (absent when none).
  return views.length > 0
    ? Object.assign(base, { mounts: { sidebarViews: views } })
    : base
}

// Ids out of order on purpose: the views come by extension id.
const sentry = extension(
  "acme.sentry",
  "Sentry",
  [
    {
      id: "errors",
      title: { en: "Errors" },
      icon: "bug",
      panel: "errors-panel",
    },
    // Its panel is not in the snapshot: left out.
    { id: "ghost", title: { en: "Ghost" }, panel: "missing" },
  ],
  [panel("acme.sentry", "errors-panel")]
)
const linear = extension(
  "acme.linear",
  "Linear",
  [
    { id: "issues", title: { en: "Issues", "zh-CN": "议题" }, panel: "issues" },
    // Titled like the extension: no grey name after it.
    { id: "cycles", title: { en: "Linear" }, panel: "cycles" },
  ],
  [panel("acme.linear", "issues"), panel("acme.linear", "cycles")]
)
const plain = extension("acme.plain", "Plain", [], [panel("acme.plain", "p")])

/** Put contributions in the store; `live` (default: all) are the ones the
 *  activation table holds. */
function show(
  list: ExtensionContributions[],
  {
    enabled = true,
    live = list,
  }: { enabled?: boolean; live?: ExtensionContributions[] } = {}
) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
    activations: new Map(
      live.map((entry) => [entry.instance, entry.activation])
    ),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B4: b4.en, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

/** The display options menu, open, with the view group first. */
function Menu() {
  return (
    <DropdownMenu open>
      <DropdownMenuTrigger>menu</DropdownMenuTrigger>
      <DropdownMenuContent>
        <ExtensionSidebarViewItems />
        <DropdownMenuItem>Sort by</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The sidebar's list area as `sidebar.tsx` switches it. */
function ListArea() {
  const view = useActiveExtensionSidebarView()
  return view ? (
    <ExtensionSidebarView panelKey={view} />
  ) : (
    <div data-testid="conversation-list" />
  )
}

function radio(name: RegExp) {
  return screen.getByRole("menuitemradio", { name })
}

beforeEach(() => {
  localStorage.clear()
  resetExtensionSidebarViewChoice()
})

afterEach(() => {
  resetExtensionsStore()
})

describe("ExtensionSidebarViewItems", () => {
  it("lists the conversations view and every active extension's sidebar views", () => {
    // Plain declares no view; a disabled extension (out of the activation
    // table) offers none.
    const away = extension(
      "acme.away",
      "Away",
      [{ id: "v", title: { en: "Away view" }, panel: "p" }],
      [panel("acme.away", "p")]
    )
    show([sentry, plain, linear, away], { live: [sentry, plain, linear] })
    render(
      <Intl>
        <Menu />
      </Intl>
    )

    expect(screen.getByText("Sidebar view")).toBeInTheDocument()
    const radios = screen.getAllByRole("menuitemradio")
    expect(radios.map((item) => item.textContent)).toEqual([
      "Conversations",
      // Extension name in grey after a view title that differs from it.
      "IssuesLinear",
      "Linear",
      "ErrorsSentry",
    ])
    // Nothing chosen: the conversation list.
    expect(radios[0]).toHaveAttribute("aria-checked", "true")
    expect(radios[3]).toHaveAttribute(
      "data-extension-sidebar-view",
      ERRORS_VIEW
    )
  })

  it("cuts a long extension name short instead of the view title", () => {
    show([sentry, plain, linear])
    render(
      <Intl>
        <Menu />
      </Intl>
    )

    const name = within(radio(/^Errors/)).getByText("Sentry")
    // The name takes what the title leaves and is cut with an ellipsis.
    expect(name).toHaveClass("min-w-0", "flex-1", "truncate")
    expect(name).not.toHaveClass("shrink-0")
    expect(name).toHaveAttribute("title", "Sentry")
    expect(within(radio(/^Errors/)).getByText("Errors")).toHaveAttribute(
      "title",
      "Errors"
    )
  })

  // E2Efix7 (E2E-R-mac O4): a short title ("探针视图") was cut while the
  // extension's name beside it kept room to spare.
  it("keeps the view title whole ahead of the extension name", () => {
    show([sentry, plain, linear])
    render(
      <Intl>
        <Menu />
      </Intl>
    )

    const title = within(radio(/^Errors/)).getByText("Errors")
    // The title does not shrink below its own width; only a title longer
    // than most of the row is cut.
    expect(title).toHaveClass("shrink-0", "max-w-[70%]", "truncate")
    const name = within(radio(/^Errors/)).getByText("Sentry")
    expect(name).not.toHaveClass("max-w-[50%]")
  })

  it("remembers the chosen view per window and falls back when its extension goes", async () => {
    const user = userEvent.setup()
    show([sentry, linear])
    render(
      <Intl>
        <Menu />
        <ListArea />
      </Intl>
    )

    await user.click(radio(/Errors/))
    // The view's key is stored (not its panel's), and the panel shows.
    expect(localStorage.getItem(VIEW_KEY)).toBe(ERRORS_VIEW)
    expect(screen.getByTestId("panel")).toHaveAttribute(
      "data-panel-key",
      ERRORS_PANEL
    )
    expect(screen.queryByTestId("conversation-list")).toBeNull()
    expect(radio(/Errors/)).toHaveAttribute("aria-checked", "true")

    // Sentry is disabled: the conversation list, the choice kept.
    act(() => show([linear]))
    expect(screen.queryByTestId("panel")).toBeNull()
    expect(screen.getByTestId("conversation-list")).toBeInTheDocument()
    expect(radio(/Conversations/)).toHaveAttribute("aria-checked", "true")
    expect(localStorage.getItem(VIEW_KEY)).toBe(ERRORS_VIEW)

    // Back (reloaded): the view shows again.
    act(() => show([{ ...sentry, activation: "acme.sentry-2" }, linear]))
    expect(screen.getByTestId("panel")).toHaveAttribute(
      "data-panel-key",
      ERRORS_PANEL
    )

    // Another window picks a different view: this one keeps its own.
    act(() => {
      localStorage.setItem(VIEW_KEY, "ext:acme.linear:issues")
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: VIEW_KEY,
          newValue: "ext:acme.linear:issues",
        })
      )
    })
    expect(screen.getByTestId("panel")).toHaveAttribute(
      "data-panel-key",
      ERRORS_PANEL
    )

    // Choosing "Conversations" is what clears it.
    await user.click(radio(/Conversations/))
    expect(localStorage.getItem(VIEW_KEY)).toBeNull()
    expect(screen.getByTestId("conversation-list")).toBeInTheDocument()
  })

  it("adds no group to the menu when no extension declares a view", () => {
    show([plain])
    render(
      <Intl>
        <Menu />
      </Intl>
    )
    expect(screen.queryAllByRole("menuitemradio")).toHaveLength(0)
    expect(screen.queryByText("Sidebar view")).toBeNull()
    expect(screen.queryByRole("separator")).toBeNull()
    expect(
      screen.getAllByRole("menuitem").map((item) => item.textContent)
    ).toEqual(["Sort by"])
  })

  it("shows the chosen view again when its extension comes back", () => {
    localStorage.setItem(VIEW_KEY, ERRORS_VIEW)
    // Reloading: its contributions are there, its activation is not yet.
    show([sentry, linear], { live: [linear] })
    render(
      <Intl>
        <ListArea />
      </Intl>
    )
    expect(screen.getByTestId("conversation-list")).toBeInTheDocument()

    act(() => show([{ ...sentry, activation: "acme.sentry-2" }, linear]))
    expect(screen.getByTestId("panel")).toHaveAttribute(
      "data-panel-key",
      ERRORS_PANEL
    )
    expect(localStorage.getItem(VIEW_KEY)).toBe(ERRORS_VIEW)
  })
})

describe("ExtensionSidebarView", () => {
  it("shows the view's panel in place of the conversation list", () => {
    localStorage.setItem(VIEW_KEY, ERRORS_VIEW)
    show([sentry])
    render(
      <Intl>
        <ListArea />
      </Intl>
    )

    const shown = screen.getByTestId("panel")
    expect(shown).toHaveAttribute("data-panel-key", ERRORS_PANEL)
    expect(shown).toHaveAttribute("data-placement", "workspace")
    expect(JSON.parse(shown.getAttribute("data-context") ?? "null")).toEqual({
      folderId: "7",
      conversationId: "42",
    })
    // On screen while it shows, whatever the aux panel's tab.
    expect(shown.parentElement).toHaveAttribute("data-panel-shown", "true")
    expect(screen.queryByTestId("conversation-list")).toBeNull()
  })

  it("renders nothing while extensions are off", () => {
    localStorage.setItem(VIEW_KEY, ERRORS_VIEW)
    show([sentry], { enabled: false })

    const { container } = render(
      <Intl>
        <ExtensionSidebarView panelKey={ERRORS_PANEL} />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()

    const active = renderHook(() => useActiveExtensionSidebarView())
    expect(active.result.current).toBeNull()
    // The choice is not touched.
    expect(localStorage.getItem(VIEW_KEY)).toBe(ERRORS_VIEW)
  })
})
