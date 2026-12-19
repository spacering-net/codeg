import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/components/workbench/workbench-content", () => ({
  WorkbenchRoutePage: ({ routeId }: { routeId: string }) => (
    <div data-testid="page">{routeId}</div>
  ),
  WorkbenchRouteStrip: ({ routeId }: { routeId: string }) => (
    <h2>title {routeId}</h2>
  ),
  WorkbenchRouteChromeActions: () => <button>action</button>,
}))

import enMessages from "@/i18n/messages/en.json"
import { useExtensionsStore } from "@/stores/extensions-store"

import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileWorkbenchScreen } from "./mobile-workbench-screen"

function renderScreen(route: "forge" | "extension", ext: string | null) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <MobileWorkbenchScreen view={{ v: "page", route, ext }} />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  window.history.replaceState(null, "", "/mobile?tab=settings")
})

describe("MobileWorkbenchScreen", () => {
  it("draws the address's page, title and buttons", () => {
    renderScreen("forge", null)
    expect(screen.getByTestId("page").textContent).toBe("forge")
    expect(screen.getByRole("heading", { name: "title forge" })).toBeTruthy()
    expect(screen.getByRole("button", { name: "action" })).toBeTruthy()
  })

  it("brings an extension's page back from the address", () => {
    act(() => useExtensionsStore.setState({ pageTarget: null }))
    renderScreen("extension", "ext:board")
    expect(useExtensionsStore.getState().pageTarget).toBe("ext:board")
  })

  it("goes back from its header", () => {
    // Opened right here: back is the tab's root.
    window.history.replaceState(
      null,
      "",
      "/mobile?tab=settings&v=page&route=forge"
    )
    renderScreen("forge", null)
    fireEvent.click(
      screen.getByRole("button", { name: enMessages.Mobile.back })
    )
    expect(window.location.search).toBe("?tab=settings")
  })
})
