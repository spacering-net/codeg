import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

const getEnabled = vi.fn<() => Promise<boolean>>()
const setEnabled = vi.fn<(enabled: boolean) => Promise<void>>()
const toastError = vi.fn()

vi.mock("@/lib/api", () => ({
  getContinueAfterRestart: () => getEnabled(),
  setContinueAfterRestart: (enabled: boolean) => setEnabled(enabled),
}))
vi.mock("sonner", () => ({ toast: { error: (m: string) => toastError(m) } }))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { AfterRestartSettingsSection } from "./after-restart-settings"

const LABEL = "Continue conversations after a restart"

function renderSection(phone = false) {
  const section = <AfterRestartSettingsSection />
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? <MobileUiProvider>{section}</MobileUiProvider> : section}
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  toastError.mockClear()
  getEnabled.mockReset().mockResolvedValue(false)
  setEnabled.mockReset().mockResolvedValue(undefined)
})
afterEach(() => cleanup())

describe("AfterRestartSettingsSection", () => {
  it.each([false, true])(
    "is one switch, on the desktop and on the phone (%s)",
    async (phone) => {
      renderSection(phone)
      const toggle = await screen.findByLabelText(LABEL)
      expect(toggle).toHaveAttribute("role", "switch")
      expect(toggle).not.toBeChecked()

      await userEvent.setup().click(toggle)
      expect(setEnabled).toHaveBeenCalledWith(true)
      expect(toggle).toBeChecked()
      await waitFor(() => expect(toggle).toBeEnabled())
    }
  )

  it("shows what is stored", async () => {
    getEnabled.mockResolvedValue(true)
    renderSection()
    expect(await screen.findByLabelText(LABEL)).toBeChecked()
  })

  it("goes back when it can't be saved", async () => {
    setEnabled.mockRejectedValue(new Error("db locked"))
    renderSection()
    const toggle = await screen.findByLabelText(LABEL)
    await userEvent.setup().click(toggle)
    await waitFor(() => expect(toastError).toHaveBeenCalled())
    expect(toggle).not.toBeChecked()
  })

  it("claims nothing while it doesn't know", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {})
    getEnabled.mockRejectedValue(new Error("offline"))
    renderSection()
    await waitFor(() => expect(console.error).toHaveBeenCalled())
    expect(screen.queryByRole("switch")).toBeNull()
  })
})
