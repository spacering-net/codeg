import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

// The sections the page is assembled from have their own tests; here they
// only have to say whether the page mounted them.
vi.mock("./pet-manager-section", () => ({
  PetManagerSection: () => <div data-testid="pet-section" />,
}))
vi.mock("./workspace-background-section", () => ({
  WorkspaceBackgroundSection: () => <div data-testid="background-section" />,
}))
vi.mock("./island-gap-section", () => ({
  IslandGapSection: () => <div data-testid="island-gap-section" />,
}))
vi.mock("./font-settings-section", () => ({
  FontSettingsSection: () => <div data-testid="font-section" />,
}))
vi.mock("./custom-style-section", () => ({
  CustomStyleSection: () => <div data-testid="custom-style-section" />,
}))
vi.mock("./chat-html-settings", () => ({
  ChatHtmlSettingsSection: () => <div data-testid="chat-html-section" />,
}))

vi.mock("./theme-decor-options", () => ({
  ThemeDecorOptions: () => <div data-testid="theme-decor-options" />,
}))

import { AppearanceSettings } from "./appearance-settings"
import { AppearanceProvider } from "@/components/appearance-provider"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"

function renderPage(wrap: (node: ReactNode) => ReactNode = (n) => n) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AppearanceProvider>{wrap(<AppearanceSettings />)}</AppearanceProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  localStorage.clear()
})

/**
 * The phone's Settings tab opens this same page. What only means something
 * on a desktop window — the picture behind the workspace's islands, the
 * chat column's width, the pet over the computer's other windows — is left
 * out there; the desktop keeps all of it.
 */
describe("AppearanceSettings on the desktop and the phone", () => {
  it("shows every section on the desktop", () => {
    renderPage()
    expect(screen.getByTestId("background-section")).toBeInTheDocument()
    expect(screen.getByTestId("pet-section")).toBeInTheDocument()
    expect(screen.getByTestId("island-gap-section")).toBeInTheDocument()
    expect(screen.getByTestId("theme-decor-options")).toBeInTheDocument()
    expect(
      screen.getByRole("heading", { name: "Chat width" })
    ).toBeInTheDocument()
  })

  it("leaves the desktop-window sections out in the phone UI", () => {
    renderPage((node) => <MobileUiProvider>{node}</MobileUiProvider>)
    expect(screen.queryByTestId("background-section")).toBeNull()
    expect(screen.queryByTestId("pet-section")).toBeNull()
    expect(screen.queryByTestId("island-gap-section")).toBeNull()
    expect(screen.queryByTestId("theme-decor-options")).toBeNull()
    expect(screen.queryByRole("heading", { name: "Chat width" })).toBeNull()
    // The rest of the page is still there.
    expect(
      screen.getByRole("heading", { name: "Chat animations" })
    ).toBeInTheDocument()
    expect(screen.getByTestId("custom-style-section")).toBeInTheDocument()
    expect(screen.getByTestId("font-section")).toBeInTheDocument()
  })
})
