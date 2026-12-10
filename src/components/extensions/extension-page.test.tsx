import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const route = vi.hoisted(() => ({
  openConversations: vi.fn(),
  setRoute: vi.fn(),
}))
vi.mock("@/contexts/workbench-route-context", () => {
  const value = () => ({
    routeId: "extension",
    isConversations: false,
    setRoute: route.setRoute,
    openConversations: route.openConversations,
  })
  return { useWorkbenchRoute: value, useOptionalWorkbenchRoute: value }
})
vi.mock("@/components/extensions/panel-context", () => ({
  useExtensionPanelContext: () => ({ folderId: "7", conversationId: "42" }),
}))
// The panel itself is the host's business: which panel the page asks for,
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

import { ExtensionPage, ExtensionPageTitle } from "./extension-page"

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
