import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/components/workbench/workbench-content", () => ({
  WorkbenchRoutePage: () => <div data-testid="route-page" />,
  WorkbenchRouteStrip: () => <h2>title</h2>,
  WorkbenchRouteChromeActions: () => null,
}))
vi.mock("@/components/extensions/panel-context", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/extensions/panel-context")
  >()),
  useExtensionPanelContext: () => ({ folderId: null, conversationId: null }),
}))
vi.mock("@/components/extensions/panel-host", () => ({
  ExtensionPanelHost: ({ panelKey }: { panelKey: string }) => (
    <iframe title={panelKey} />
  ),
}))

import enMessages from "@/i18n/messages/en.json"
import type { ExtensionContributions } from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import type { MobileView } from "../mobile-location"
import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileExtensionHost } from "./mobile-extension-host"

const BOARD = "ext:acme.board:board"

function board(keepPagesAlive: boolean): ExtensionContributions {
  return {
    instance: "acme.board",
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: "Acme" },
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
          placements: ["page"],
          nav: {},
          ui: "frame",
        },
      },
    ],
    statusBar: [],
    navBadges: [],
    ...(keepPagesAlive ? { keepPagesAlive } : {}),
  }
}

const page = (ext: string | null): MobileView => ({
  v: "page",
  route: "extension",
  ext,
})

function renderHost(view: MobileView | null, keep = false) {
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    extensions: new Map([["acme.board", board(keep)]]),
    pageTarget: null,
  })
  const tree = (next: MobileView | null) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <MobileExtensionHost view={next} />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
  const { container, rerender } = render(tree(view))
  return { container, go: (next: MobileView | null) => rerender(tree(next)) }
}

beforeEach(() => {
  window.history.replaceState(null, "", "/mobile?tab=settings")
})
afterEach(() => {
  resetExtensionsStore()
})

describe("MobileExtensionHost", () => {
  it("draws nothing until an extension's page is opened", () => {
    const { container, go } = renderHost(null, true)
    expect(container.querySelector("section")).toBeNull()
    go({ v: "page", route: "forge", ext: null })
    expect(container.querySelector("section")).toBeNull()
  })

  it("brings an extension's page back from the address", () => {
    renderHost(page(BOARD))
    expect(useExtensionsStore.getState().pageTarget).toBe(BOARD)
    expect(screen.getByTitle(BOARD)).toBeInTheDocument()
    expect(screen.getByRole("heading", { name: "title" })).toBeInTheDocument()
  })

  it("closes the page on the way back", () => {
    const { container, go } = renderHost(page(BOARD))
    go(null)
    expect(container.querySelector("section")).toBeNull()
  })

  it("keeps a page its extension keeps alive, hidden, and shows it again", () => {
    const { container, go } = renderHost(page(BOARD), true)
    const frame = screen.getByTitle(BOARD)
    const parent = frame.parentElement
    const section = container.querySelector("section")!

    go({ v: "conv", id: 7 } as MobileView)
    expect(section).toHaveClass("invisible")
    expect(section).toHaveAttribute("inert")
    expect(screen.queryByTestId("route-page")).toBeNull()
    expect(screen.getByTitle(BOARD)).toBe(frame)

    go(page(BOARD))
    expect(section).not.toHaveClass("invisible")
    expect(section).not.toHaveAttribute("inert")
    expect(screen.getByTitle(BOARD)).toBe(frame)
    expect(frame.parentElement).toBe(parent)
  })
})
