import type { ReactNode } from "react"
import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { OnboardingPageProps } from "@/components/onboarding/onboarding-page"

const nav = vi.hoisted(() => ({ replace: vi.fn(), search: "" }))
vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace: nav.replace }),
  useSearchParams: () => new URLSearchParams(nav.search),
}))
const shell = vi.hoisted(() => ({ ownWindow: false, close: vi.fn() }))
vi.mock("@/lib/browser/window-label", () => ({
  isWelcomeWindow: () => shell.ownWindow,
}))
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ close: shell.close }),
}))
vi.mock("@/contexts/remote-connection-context", () => ({
  RemoteConnectionGate: ({ children }: { children: ReactNode }) => children,
}))
vi.mock("@/components/layout/app-title-bar", () => ({
  AppTitleBar: ({ center }: { center?: ReactNode }) => (
    <header>{center}</header>
  ),
}))
vi.mock("@/components/ui/app-toaster", () => ({ AppToaster: () => null }))
// The page itself is tested on its own; here only what this route hands it
// and where its way out leads matter.
vi.mock("@/components/onboarding/onboarding-page", () => ({
  OnboardingPage: ({
    initialSection,
    focusInstance,
    onExit,
  }: OnboardingPageProps) => (
    <div
      data-testid="onboarding"
      data-section={initialSection ?? ""}
      data-agent={focusInstance ?? ""}
    >
      <button type="button" onClick={onExit}>
        Leave
      </button>
    </div>
  ),
}))

import WelcomePage from "./page"

function renderWelcome(search: string) {
  nav.search = search
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <WelcomePage />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  nav.replace.mockClear()
  shell.ownWindow = false
  shell.close.mockReset()
  localStorage.clear()
})
afterEach(() => cleanup())

describe("/welcome", () => {
  it("hands the workspace its entry query back, and nothing of its own", async () => {
    renderWelcome(
      "section=agents&agent=codex&next=%3Fsrn%3Dok%26harness%3Dpack"
    )
    const page = await screen.findByTestId("onboarding")
    expect(page).toHaveAttribute("data-section", "agents")
    expect(page).toHaveAttribute("data-agent", "codex")

    await userEvent.click(screen.getByRole("button", { name: "Leave" }))
    expect(nav.replace).toHaveBeenCalledWith("/workspace?srn=ok&harness=pack")
  })

  it("leaves to the bare workspace when it came with no query", async () => {
    renderWelcome("section=agents")
    await userEvent.click(await screen.findByRole("button", { name: "Leave" }))
    expect(nav.replace).toHaveBeenCalledWith("/workspace")
  })

  it("closes the desktop window of its own instead", async () => {
    shell.ownWindow = true
    renderWelcome("agent=codex")
    await userEvent.click(await screen.findByRole("button", { name: "Leave" }))
    await waitFor(() => expect(shell.close).toHaveBeenCalledTimes(1))
    expect(nav.replace).not.toHaveBeenCalled()
  })

  it("never follows a next that isn't a query", async () => {
    renderWelcome("next=%2F%2Fevil.test%2Fx")
    await userEvent.click(await screen.findByRole("button", { name: "Leave" }))
    expect(nav.replace).toHaveBeenCalledWith("/workspace")
  })
})
