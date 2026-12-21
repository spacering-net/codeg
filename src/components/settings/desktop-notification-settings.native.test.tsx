import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/notification", () => ({
  getNotificationPermission: () => "granted",
  requestNotificationPermission: async () => "granted",
  openSystemNotificationSettings: async () => undefined,
  getNotificationIdentity: async () => null,
}))
vi.mock("@/lib/desktop-notification", () => ({
  sendTestNotification: async () => undefined,
}))
// The push section under it has tests of its own; here it only has to stay.
vi.mock("@/components/settings/relay-push-settings", () => ({
  RelayPushSettingsSection: () => <div data-testid="push-section" />,
}))

import { DesktopNotificationSettingsSection } from "./desktop-notification-settings"
import enMessages from "@/i18n/messages/en.json"
import { resetDesktopNotificationPrefsCacheForTests } from "@/lib/desktop-notification-prefs"

function renderSection() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DesktopNotificationSettingsSection />
    </NextIntlClientProvider>
  )
}

const marked = window as unknown as Record<string, unknown>

beforeEach(() => {
  localStorage.clear()
  resetDesktopNotificationPrefsCacheForTests()
})

afterEach(() => {
  delete marked.__CODEG_MOBILE__
})

/**
 * Inside the Codeg mobile app the page is in the app's WebView, which has no
 * notification permission of its own to ask for: the phone is alerted by the
 * app's push. So the browser's permission flow gives way to one line saying
 * where that is set up, and the push section under it stays.
 */
describe("DesktopNotificationSettingsSection in the Codeg app", () => {
  it("offers the browser's notifications outside the app", () => {
    renderSection()
    expect(
      screen.getByRole("switch", { name: /desktop notifications/i })
    ).toBeInTheDocument()
    expect(
      screen.queryByText(enMessages.DesktopNotificationSettings.nativeAppNote)
    ).toBeNull()
    expect(screen.getByTestId("push-section")).toBeInTheDocument()
  })

  it("says where push is set up instead, inside the app", async () => {
    marked.__CODEG_MOBILE__ = {}
    renderSection()
    expect(
      await screen.findByText(
        enMessages.DesktopNotificationSettings.nativeAppNote
      )
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("switch", { name: /desktop notifications/i })
    ).toBeNull()
    expect(screen.getByTestId("push-section")).toBeInTheDocument()
  })
})
