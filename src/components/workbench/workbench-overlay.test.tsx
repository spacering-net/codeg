import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

const route = vi.hoisted(() => ({ routeId: "conversations" }))
vi.mock("@/contexts/workbench-route-context", () => {
  const value = () => ({
    routeId: route.routeId,
    isConversations: route.routeId === "conversations",
    setRoute: vi.fn(),
    openConversations: vi.fn(),
  })
  return { useWorkbenchRoute: value, useOptionalWorkbenchRoute: value }
})
vi.mock("@/components/layout/chrome-reserve", () => ({
  ChromeReserve: () => null,
}))
vi.mock("@/components/workbench/workbench-content", () => ({
  WorkbenchRoutePage: () =>
    route.routeId === "conversations" ? null : (
      <div data-testid="route-page">{route.routeId}</div>
    ),
  WorkbenchRouteStrip: () =>
    route.routeId === "conversations" ? null : <h1>{route.routeId}</h1>,
  useHasWorkbenchRouteStrip: () => route.routeId !== "conversations",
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

import { NarrowWorkbenchOverlay, WorkbenchOverlay } from "./workbench-overlay"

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

afterEach(() => {
  resetExtensionsStore()
  route.routeId = "conversations"
})

describe.each([
  ["desktop", () => <WorkbenchOverlay leftCornerWidth={80} />],
  ["narrow", () => <NarrowWorkbenchOverlay />],
])("the %s workbench overlay", (_, overlay) => {
  function renderAt(routeId: string, keep: boolean) {
    useExtensionsStore.setState({
      enabled: true,
      phase: "ready",
      extensions: new Map([["acme.board", board(keep)]]),
      pageTarget: BOARD,
    })
    // A fresh element each time: the route is read while rendering.
    const tree = () => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        {overlay()}
      </NextIntlClientProvider>
    )
    route.routeId = routeId
    const view = render(tree())
    return {
      container: view.container,
      go: (next: string) => {
        route.routeId = next
        view.rerender(tree())
      },
    }
  }

  it("mounts nothing on the conversations", () => {
    const { container, go } = renderAt("conversations", true)
    expect(container).toBeEmptyDOMElement()
    go("tasks")
    expect(screen.getByTestId("route-page")).toHaveTextContent("tasks")
    expect(container.querySelector("iframe")).toBeNull()
    go("conversations")
    expect(container).toBeEmptyDOMElement()
  })

  it("closes an extension's page as it is left", () => {
    const { container, go } = renderAt("extension", false)
    expect(screen.getByTitle(BOARD)).toBeInTheDocument()
    go("conversations")
    expect(container).toBeEmptyDOMElement()
  })

  it("keeps a page alive across the conversations and other pages", () => {
    const { container, go } = renderAt("extension", true)
    const overlayBox = container.firstElementChild!
    const frame = screen.getByTitle(BOARD)
    const parent = frame.parentElement
    expect(overlayBox).not.toHaveAttribute("inert")

    go("conversations")
    // Out of sight and reach, with nothing else in it.
    expect(container.firstElementChild).toBe(overlayBox)
    expect(overlayBox).toHaveClass("invisible")
    expect(overlayBox).toHaveAttribute("inert")
    expect(screen.queryByTestId("route-page")).toBeNull()
    expect(screen.getByTitle(BOARD)).toBe(frame)

    go("tasks")
    expect(overlayBox).not.toHaveClass("invisible")
    expect(overlayBox).not.toHaveAttribute("inert")
    expect(screen.getByTestId("route-page")).toHaveTextContent("tasks")
    expect(frame.closest("[data-extension-page]")).toHaveClass("invisible")

    go("extension")
    expect(screen.getByTitle(BOARD)).toBe(frame)
    // Never moved: a moved iframe reloads.
    expect(frame.parentElement).toBe(parent)
    expect(frame.closest("[data-extension-page]")).not.toHaveClass("invisible")
  })

  it("goes from the conversations once the page is no longer kept", () => {
    const { container, go } = renderAt("extension", true)
    go("conversations")
    expect(container).not.toBeEmptyDOMElement()
    act(() =>
      useExtensionsStore.setState({
        extensions: new Map([["acme.board", board(false)]]),
      })
    )
    expect(container).toBeEmptyDOMElement()
  })
})
