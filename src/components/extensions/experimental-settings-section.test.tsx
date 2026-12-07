import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  state: { enabled: false, known: false },
  save: vi.fn<(enabled: boolean) => Promise<boolean>>(),
  toastError: vi.fn(),
}))

vi.mock("@/lib/extensions/experimental", () => ({
  useExtensionsSwitch: () => h.state,
  saveExtensionsEnabled: h.save,
}))

vi.mock("sonner", () => ({ toast: { error: h.toastError } }))

import fragment from "@/i18n/extensions/F0.json"

import { ExperimentalSettingsSection } from "./experimental-settings-section"

const m = fragment.en.experimental

function renderSection() {
  return render(
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { F0: fragment.en } }}
    >
      <ExperimentalSettingsSection />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  h.state = { enabled: false, known: false }
  h.save.mockReset()
  h.toastError.mockReset()
})

describe("ExperimentalSettingsSection", () => {
  it("shows the switch off and inert until the stored value is read", () => {
    renderSection()
    expect(screen.getByText(m.title)).toBeInTheDocument()
    const toggle = screen.getByRole("switch", { name: m.extensions.title })
    expect(toggle).not.toBeChecked()
    expect(toggle).toBeDisabled()
  })

  it("saves the new value", async () => {
    h.state = { enabled: false, known: true }
    h.save.mockResolvedValue(true)
    const user = userEvent.setup()
    renderSection()
    await user.click(screen.getByRole("switch", { name: m.extensions.title }))
    expect(h.save).toHaveBeenCalledWith(true)
  })

  it("reports a failed save", async () => {
    h.state = { enabled: false, known: true }
    h.save.mockRejectedValue({ code: "database_error", message: "disk full" })
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    const user = userEvent.setup()
    renderSection()
    await user.click(screen.getByRole("switch", { name: m.extensions.title }))
    expect(h.toastError).toHaveBeenCalledWith(m.saveFailed, {
      description: "disk full",
    })
    expect(
      screen.getByRole("switch", { name: m.extensions.title })
    ).not.toBeChecked()
    error.mockRestore()
  })
})
