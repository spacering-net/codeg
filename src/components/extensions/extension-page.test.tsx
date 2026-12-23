import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, type ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const route = vi.hoisted(() => ({
  openConversations: vi.fn(),
  setRoute: vi.fn(),
}))
// Each panel host mounted, by key, in order.
const mounts = vi.hoisted(() => [] as string[])
vi.mock("@/contexts/workbench-route-context", () => {
  const value = () => ({
    routeId: "extension",
    isConversations: false,
    setRoute: route.setRoute,
    openConversations: route.openConversations,
  })
  return { useWorkbenchRoute: value, useOptionalWorkbenchRoute: value }
})
vi.mock("@/components/extensions/panel-context", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/extensions/panel-context")
  >()),
  useExtensionPanelContext: () => ({ folderId: "7", conversationId: "42" }),
}))
// The panel itself is the host's business: which panel the page asks for,
// where, with what context, and whether it is told it is shown is what
// matters here.
vi.mock("@/components/extensions/panel-host", async () => {
  const { useExtensionPanelShown } =
    await import("@/components/extensions/panel-context")
  const { useOverlayHostHidden } =
    await import("@/components/ui/overlay-host-hidden")
  return {
    ExtensionPanelHost: ({
      panelKey,
      placement,
      context,
    }: {
      panelKey: string
      placement: string
      context: unknown
    }) => {
      const shown = useExtensionPanelShown()
      const overlaysHidden = useOverlayHostHidden()
      useEffect(() => {
        mounts.push(panelKey)
      }, [panelKey])
      return (
        <div
          data-testid="panel"
          data-panel-key={panelKey}
          data-placement={placement}
          data-shown={String(shown)}
          data-overlays-hidden={String(overlaysHidden)}
          data-context={JSON.stringify(context)}
        />
      )
    },
  }
})

import enMessages from "@/i18n/messages/en.json"
import fragment from "@/i18n/extensions/U3.json"
import type {
  ExtensionContributions,
  PanelPlacement,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionPage,
  ExtensionPages,
  ExtensionPageTitle,
  useExtensionPages,
} from "./extension-page"

const m = fragment.en
const BOARD = "ext:acme.linear:board"

function linear(
  title: string,
  placements: PanelPlacement[] = ["workspace", "page"]
): ExtensionContributions {
  return {
    instance: "acme.linear",
    activation: "a1",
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
        key: BOARD,
        panel: {
          id: "board",
          title: { en: "Board" },
          placements,
          nav: {},
          ui: "frame",
        },
      },
    ],
    statusBar: [],
    navBadges: [],
  }
}

function open(extension: ExtensionContributions | null, target = BOARD) {
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    extensions: extension
      ? new Map([[extension.instance, extension]])
      : new Map(),
    pageTarget: target,
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ ...enMessages, extensions: { U3: m } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

/** A host of the workbench pages: the route's own part while it is on the
 *  extension route, and the pages (as `WorkbenchOverlay` draws them). */
function Host({ active = true }: { active?: boolean }) {
  const pages = useExtensionPages(active)
  return (
    <>
      {active ? <ExtensionPage /> : null}
      <ExtensionPages {...pages} />
    </>
  )
}

beforeEach(() => {
  route.openConversations.mockReset()
  route.setRoute.mockReset()
  mounts.length = 0
})

afterEach(() => {
  resetExtensionsStore()
})

describe("ExtensionPage / ExtensionPageTitle", () => {
  it("shows the target panel in page placement", () => {
    open(linear("Linear"))
    render(
      <Intl>
        <Host />
      </Intl>
    )
    const panel = screen.getByTestId("panel")
    expect(panel).toHaveAttribute("data-panel-key", BOARD)
    expect(panel).toHaveAttribute("data-placement", "page")
    expect(JSON.parse(panel.dataset.context ?? "null")).toEqual({
      folderId: "7",
      conversationId: "42",
    })
    expect(route.openConversations).not.toHaveBeenCalled()
  })

  it("titles the page with the panel title and the extension name in grey", () => {
    open(linear("Linear"))
    const { container } = render(
      <Intl>
        <ExtensionPageTitle />
      </Intl>
    )
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Board")
    const name = container.querySelector("[data-extension-page-name]")
    expect(name).toHaveTextContent("Linear")
    expect(name).toHaveClass("text-muted-foreground", "text-[0.6875rem]")
  })

  it("leaves the extension name out when the panel title already says it", () => {
    open(linear("Board"))
    const { container, unmount } = render(
      <Intl>
        <ExtensionPageTitle />
      </Intl>
    )
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Board")
    expect(container.querySelector("[data-extension-page-name]")).toBeNull()
    unmount()

    // Any case (containing it counts too: see `nameHint`).
    open(linear("BOARD"))
    const again = render(
      <Intl>
        <ExtensionPageTitle />
      </Intl>
    )
    expect(
      again.container.querySelector("[data-extension-page-name]")
    ).toBeNull()
  })

  it("shows the unavailable note when the target panel is gone", () => {
    // Its extension went away.
    open(null)
    const { unmount } = render(
      <Intl>
        <Host />
        <ExtensionPageTitle />
      </Intl>
    )
    expect(screen.getByRole("status")).toHaveTextContent(m.page.unavailable)
    expect(screen.queryByTestId("panel")).toBeNull()
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent(
      m.page.untitled
    )
    unmount()

    // Still there, but no longer offered as a page.
    open(linear("Linear", ["workspace"]))
    render(
      <Intl>
        <Host />
      </Intl>
    )
    expect(screen.getByRole("status")).toHaveTextContent(m.page.unavailable)
  })

  it("leaves the page for the conversations when extensions are switched off", () => {
    open(linear("Linear"))
    useExtensionsStore.setState({ enabled: false })
    const { container } = render(
      <Intl>
        <Host />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
    expect(route.openConversations).toHaveBeenCalled()
  })
})

/** An extension `instance` with one page panel, `ext:<instance>:page`,
 *  keeping its pages alive unless `keep` is false. */
function pageExtension(
  instance: string,
  {
    activation = "a1",
    placements = ["page"],
    keep = true,
  }: {
    activation?: string
    placements?: PanelPlacement[]
    keep?: boolean
  } = {}
): ExtensionContributions {
  return {
    ...linear(instance),
    instance,
    activation,
    // Left out when false, as the backend does.
    ...(keep ? { keepPagesAlive: true } : {}),
    panels: [
      {
        key: `ext:${instance}:page`,
        panel: {
          id: "page",
          title: { en: instance },
          placements,
          nav: {},
          ui: "frame",
        },
      },
    ],
  }
}

const pageKey = (instance: string) => `ext:${instance}:page`

function show(instance: string) {
  act(() => {
    useExtensionsStore.setState({ pageTarget: pageKey(instance) })
  })
}

function install(...extensions: ExtensionContributions[]) {
  act(() => {
    useExtensionsStore.setState({
      extensions: new Map(extensions.map((ext) => [ext.instance, ext])),
    })
  })
}

/** The mounted page of `instance`, or `null`. */
function mountedPage(container: HTMLElement, instance: string) {
  return container.querySelector<HTMLElement>(
    `[data-extension-page="${pageKey(instance)}"]`
  )
}

function mountedKeys(container: HTMLElement) {
  return [
    ...container.querySelectorAll<HTMLElement>("[data-extension-page]"),
  ].map((node) => node.dataset.extensionPage)
}

function renderPages(...extensions: ExtensionContributions[]) {
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    extensions: new Map(extensions.map((ext) => [ext.instance, ext])),
    pageTarget: pageKey(extensions[0].instance),
  })
  const view = render(
    <Intl>
      <Host />
    </Intl>
  )
  return {
    container: view.container,
    /** Leaves the extension route, or comes back to it. */
    setActive: (active: boolean) =>
      view.rerender(
        <Intl>
          <Host active={active} />
        </Intl>
      ),
  }
}

describe("a page left", () => {
  it("is unmounted at once, for another extension's page or another view", () => {
    const { container, setActive } = renderPages(
      pageExtension("x.a", { keep: false }),
      pageExtension("x.b", { keep: false })
    )
    show("x.b")
    expect(mountedKeys(container)).toEqual([pageKey("x.b")])
    setActive(false)
    expect(mountedKeys(container)).toEqual([])
    setActive(true)
    expect(mounts).toEqual([pageKey("x.a"), pageKey("x.b"), pageKey("x.b")])
  })

  it("stays as it was, hidden, when its extension keeps its pages alive", () => {
    const { container } = renderPages(
      pageExtension("x.a"),
      pageExtension("x.b")
    )
    const a = mountedPage(container, "x.a")!
    show("x.b")
    show("x.a")

    // Each mounted once: going back to A did not rebuild it.
    expect(mounts).toEqual([pageKey("x.a"), pageKey("x.b")])
    expect(mountedPage(container, "x.a")).toBe(a)
    const b = mountedPage(container, "x.b")!
    expect(a).not.toHaveClass("invisible")
    expect(a).not.toHaveAttribute("inert")
    expect(b).toHaveClass("invisible")
    expect(b).toHaveAttribute("inert")
    const panelOf = (page: HTMLElement) =>
      page.querySelector("[data-testid=panel]")
    // Each told whether it is the one on screen; their portaled dialogs hide
    // with them.
    expect(panelOf(a)).toHaveAttribute("data-shown", "true")
    expect(panelOf(a)).toHaveAttribute("data-overlays-hidden", "false")
    expect(panelOf(b)).toHaveAttribute("data-shown", "false")
    expect(panelOf(b)).toHaveAttribute("data-overlays-hidden", "true")
    // Never reordered (moving an iframe reloads it).
    expect(mountedKeys(container)).toEqual([pageKey("x.a"), pageKey("x.b")])
  })

  it("stays hidden on another view too", () => {
    const { container, setActive } = renderPages(pageExtension("x.a"))
    const a = mountedPage(container, "x.a")!
    setActive(false)
    expect(mountedPage(container, "x.a")).toBe(a)
    expect(a).toHaveClass("invisible")
    setActive(true)
    expect(mountedPage(container, "x.a")).toBe(a)
    expect(a).not.toHaveClass("invisible")
    expect(mounts).toEqual([pageKey("x.a")])
  })

  it("follows its own extension's choice beside others'", () => {
    const { container } = renderPages(
      pageExtension("x.a"),
      pageExtension("x.b", { keep: false }),
      pageExtension("x.c")
    )
    show("x.b")
    show("x.c")
    expect(mountedKeys(container)).toEqual([pageKey("x.a"), pageKey("x.c")])
  })

  it("is kept however many there are", () => {
    const names = Array.from({ length: 8 }, (_, index) => `x.p${index}`)
    const { container } = renderPages(
      ...names.map((name) => pageExtension(name))
    )
    for (const name of names.slice(1)) show(name)
    expect(mountedKeys(container)).toEqual(names.map(pageKey))
  })
})

describe("a kept page", () => {
  it("goes once the user stops keeping it, if it is hidden", () => {
    const { container } = renderPages(
      pageExtension("x.a"),
      pageExtension("x.b")
    )
    show("x.b")
    const b = mountedPage(container, "x.b")!
    install(
      pageExtension("x.a", { keep: false }),
      pageExtension("x.b", { keep: false })
    )
    // The one on screen is untouched until it is left.
    expect(mountedKeys(container)).toEqual([pageKey("x.b")])
    expect(mountedPage(container, "x.b")).toBe(b)

    // Kept again while shown: the same page, now staying.
    install(pageExtension("x.a", { keep: false }), pageExtension("x.b"))
    show("x.a")
    expect(mountedPage(container, "x.b")).toBe(b)
    expect(mounts.filter((key) => key === pageKey("x.b"))).toHaveLength(1)
  })

  it("goes when its extension is reloaded, disabled or no longer offers it", () => {
    const { container } = renderPages(
      pageExtension("x.a"),
      pageExtension("x.b"),
      pageExtension("x.c")
    )
    show("x.b")
    show("x.c")
    show("x.a")
    expect(mountedKeys(container)).toHaveLength(3)

    // B reloaded (a new activation), C no longer a page.
    install(
      pageExtension("x.a"),
      pageExtension("x.b", { activation: "a2" }),
      pageExtension("x.c", { placements: ["workspace"] })
    )
    expect(mountedKeys(container)).toEqual([pageKey("x.a")])

    // Going back to B opens it at its new activation.
    mounts.length = 0
    show("x.b")
    expect(mounts).toEqual([pageKey("x.b")])

    // A disabled while hidden: gone.
    install(pageExtension("x.b", { activation: "a2" }))
    expect(mountedKeys(container)).toEqual([pageKey("x.b")])
  })

  it("goes with extensions switched off, on whatever view", () => {
    const { container, setActive } = renderPages(pageExtension("x.a"))
    setActive(false)
    expect(mountedKeys(container)).toEqual([pageKey("x.a")])
    act(() => useExtensionsStore.setState({ enabled: false }))
    expect(mountedKeys(container)).toEqual([])
  })

  it("stays hidden behind the unavailable note", () => {
    const { container } = renderPages(
      pageExtension("x.a"),
      pageExtension("x.b")
    )
    show("x.b")
    // B goes away while shown.
    install(pageExtension("x.a"))
    expect(screen.getByRole("status")).toHaveTextContent(m.page.unavailable)
    expect(mountedKeys(container)).toEqual([pageKey("x.a")])
    expect(mountedPage(container, "x.a")).toHaveClass("invisible")
  })
})

describe("panel context", () => {
  it("has no folder for a draft tab's 0 placeholder", async () => {
    // The real module: this file mocks it for the page tests above.
    const { panelContextOf } = await vi.importActual<
      typeof import("@/components/extensions/panel-context")
    >("@/components/extensions/panel-context")

    expect(panelContextOf(0, null)).toEqual({
      folderId: null,
      conversationId: null,
    })
    expect(panelContextOf(null, 42)).toEqual({
      folderId: null,
      conversationId: "42",
    })
    expect(panelContextOf(7, 42)).toEqual({
      folderId: "7",
      conversationId: "42",
    })
  })
})
