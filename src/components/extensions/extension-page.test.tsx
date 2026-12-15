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
  ExtensionPageTitle,
  KEPT_PAGES_MAX,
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
        <ExtensionPage />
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
        <ExtensionPage />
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
        <ExtensionPage />
      </Intl>
    )
    expect(screen.getByRole("status")).toHaveTextContent(m.page.unavailable)
  })

  it("leaves the page for the conversations when extensions are switched off", () => {
    open(linear("Linear"))
    useExtensionsStore.setState({ enabled: false })
    const { container } = render(
      <Intl>
        <ExtensionPage />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
    expect(route.openConversations).toHaveBeenCalled()
  })
})

/** An extension `instance` with one page panel, `ext:<instance>:page`. */
function pageExtension(
  instance: string,
  activation = "a1",
  placements: PanelPlacement[] = ["page"]
): ExtensionContributions {
  return {
    ...linear(instance),
    instance,
    activation,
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

/** The kept page wrapper of `instance`, or `null`. */
function keptPage(container: HTMLElement, instance: string) {
  return container.querySelector<HTMLElement>(
    `[data-extension-page="${pageKey(instance)}"]`
  )
}

function renderPages(...instances: string[]) {
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    extensions: new Map(
      instances.map((instance) => [instance, pageExtension(instance)])
    ),
    pageTarget: pageKey(instances[0]),
  })
  return render(
    <Intl>
      <ExtensionPage />
    </Intl>
  )
}

describe("ExtensionPage keeps visited pages mounted", () => {
  it("going back to a page finds it as it was, the other hidden", () => {
    const { container } = renderPages("x.a", "x.b")
    show("x.b")
    show("x.a")

    // Each mounted once: going back to A did not rebuild it.
    expect(mounts).toEqual([pageKey("x.a"), pageKey("x.b")])
    const a = keptPage(container, "x.a")!
    const b = keptPage(container, "x.b")!
    expect(a).not.toHaveClass("invisible")
    expect(a).not.toHaveAttribute("inert")
    expect(b).toHaveClass("invisible")
    expect(b).toHaveAttribute("inert")
    // Each told whether it is the one on screen.
    expect(a.querySelector("[data-testid=panel]")).toHaveAttribute(
      "data-shown",
      "true"
    )
    expect(b.querySelector("[data-testid=panel]")).toHaveAttribute(
      "data-shown",
      "false"
    )
    // Their portaled dialogs hide with them.
    expect(a.querySelector("[data-testid=panel]")).toHaveAttribute(
      "data-overlays-hidden",
      "false"
    )
    expect(b.querySelector("[data-testid=panel]")).toHaveAttribute(
      "data-overlays-hidden",
      "true"
    )
    // Never reordered (moving an iframe reloads it).
    expect(
      [...container.querySelectorAll("[data-extension-page]")].map(
        (node) => (node as HTMLElement).dataset.extensionPage
      )
    ).toEqual([pageKey("x.a"), pageKey("x.b")])
  })

  it(`keeps at most ${KEPT_PAGES_MAX}, dropping the least recently shown`, () => {
    const names = Array.from(
      { length: KEPT_PAGES_MAX + 1 },
      (_, index) => `x.p${index}`
    )
    const { container } = renderPages(...names)
    for (const name of names.slice(1, KEPT_PAGES_MAX)) show(name)
    // Back to the first: now the second is the least recently shown.
    show(names[0])
    show(names[KEPT_PAGES_MAX])

    expect(container.querySelectorAll("[data-extension-page]")).toHaveLength(
      KEPT_PAGES_MAX
    )
    expect(keptPage(container, names[1])).toBeNull()
    expect(keptPage(container, names[0])).not.toBeNull()
    expect(keptPage(container, names[KEPT_PAGES_MAX])).not.toHaveClass(
      "invisible"
    )

    // The dropped one opens fresh.
    mounts.length = 0
    show(names[1])
    expect(mounts).toEqual([pageKey(names[1])])
  })

  it("drops a kept page whose extension is reloaded, disabled or no longer offers it", () => {
    const { container } = renderPages("x.a", "x.b", "x.c")
    show("x.b")
    show("x.c")
    show("x.a")
    expect(container.querySelectorAll("[data-extension-page]")).toHaveLength(3)

    // B reloaded (a new activation), C no longer a page.
    install(
      pageExtension("x.a"),
      pageExtension("x.b", "a2"),
      pageExtension("x.c", "a1", ["workspace"])
    )
    expect(keptPage(container, "x.a")).not.toBeNull()
    expect(keptPage(container, "x.b")).toBeNull()
    expect(keptPage(container, "x.c")).toBeNull()

    // Going back to B opens it at its new activation.
    mounts.length = 0
    show("x.b")
    expect(mounts).toEqual([pageKey("x.b")])

    // A disabled while hidden: gone.
    install(pageExtension("x.b", "a2"))
    expect(keptPage(container, "x.a")).toBeNull()
    expect(keptPage(container, "x.b")).not.toBeNull()
  })

  it("keeps the others hidden behind the unavailable note", () => {
    const { container } = renderPages("x.a", "x.b")
    show("x.b")
    // B goes away while shown.
    install(pageExtension("x.a"))
    expect(screen.getByRole("status")).toHaveTextContent(m.page.unavailable)
    expect(keptPage(container, "x.b")).toBeNull()
    expect(keptPage(container, "x.a")).toHaveClass("invisible")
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
