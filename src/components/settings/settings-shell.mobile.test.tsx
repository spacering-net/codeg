import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ replaceInto: vi.fn() }))
vi.mock("next/navigation", () => ({
  usePathname: () => "/settings/appearance",
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
}))
vi.mock("@/lib/mobile-ui", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/mobile-ui")>()),
  replaceInto: h.replaceInto,
}))

import enMessages from "@/i18n/messages/en.json"

import { SettingsShell } from "./settings-shell"

function renderShell() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SettingsShell>
        <p>page</p>
      </SettingsShell>
    </NextIntlClientProvider>
  )
}

afterEach(() => {
  h.replaceInto.mockReset()
  window.history.replaceState(null, "", "/")
})

describe("SettingsShell from the phone UI", () => {
  it("leads back to the phone's me tab, in place of the settings' entry", () => {
    window.history.replaceState(null, "", "/settings/appearance?from=mobile")
    const { container } = renderShell()
    fireEvent.click(
      screen.getByRole("button", { name: enMessages.Mobile.back })
    )
    expect(h.replaceInto).toHaveBeenCalledWith(
      "/mobile?tab=settings",
      expect.any(Function)
    )
    expect((container.firstElementChild as HTMLElement).className).toContain(
      "h-dvh"
    )
  })

  it("is as it was anywhere else", () => {
    window.history.replaceState(null, "", "/settings/appearance")
    const { container } = renderShell()
    expect(
      screen.queryByRole("button", { name: enMessages.Mobile.back })
    ).toBeNull()
    expect((container.firstElementChild as HTMLElement).className).toContain(
      "h-screen"
    )
  })
})
