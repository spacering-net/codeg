import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

const remoteAccess = vi.hoisted(() => ({ ui: true, embedded: false }))
vi.mock("@/lib/remote-access/use-remote-access", () => ({
  hasRemoteAccessUi: () => remoteAccess.ui,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => remoteAccess.embedded,
  isReachedThroughRelay: () => remoteAccess.embedded,
}))

// It is behind the page and needs the appearance provider of the root layout.
vi.mock("@/components/theme-scene", () => ({ ThemeScene: () => null }))
vi.mock("next/navigation", () => ({
  usePathname: () => "/settings/appearance",
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
}))

import enMessages from "@/i18n/messages/en.json"

import { desktopSettingsNav } from "./settings-catalog"
import { SettingsShell, showsRemoteAccessNav } from "./settings-shell"

/** The window's nav where Remote access is listed (a browser on direct
 *  access) or not (a remote workspace window). */
function settingsNavItemsFor(options: { remoteAccess: boolean }) {
  remoteAccess.ui = options.remoteAccess
  remoteAccess.embedded = false
  return desktopSettingsNav()
}

const ALL = { remoteAccess: true }

afterEach(() => {
  remoteAccess.ui = true
  remoteAccess.embedded = false
  window.history.replaceState(null, "", "/")
})

describe("settingsNavItemsFor", () => {
  it("lists the pages in the order the window always has", () => {
    // Derived from the catalog now; the desktop's nav must not move.
    expect(settingsNavItemsFor(ALL).map((item) => item.href)).toEqual([
      "/settings/appearance",
      "/settings/general",
      "/settings/collaboration",
      "/settings/agents",
      "/settings/model-providers",
      "/settings/quick-messages",
      "/settings/browser",
      "/settings/computer-use",
      "/settings/voice",
      "/settings/shortcuts",
      "/settings/version-control",
      "/settings/chat-channels",
      "/settings/remote-access",
      "/settings/logs",
      "/settings/system",
    ])
  })

  it("drops Remote access where it is not listed, and nothing else", () => {
    const labels = settingsNavItemsFor({ remoteAccess: false }).map(
      (item) => item.labelKey
    )
    expect(labels).not.toContain("remote_access")
    // The Browser page is mostly a desktop browser engine, but site rules,
    // what a server starting in a terminal does and the terminal's link menu
    // all still decide something here — and this page is the only place they
    // can be set, so the entry has to lead there.
    expect(labels).toContain("browser")
    expect(labels).toEqual(
      settingsNavItemsFor(ALL)
        .map((item) => item.labelKey)
        .filter((label) => label !== "remote_access")
    )
  })

  it("routes Remote access to its page; the Web service page is gone", () => {
    const hrefs = settingsNavItemsFor(ALL).map((item) => item.href)
    expect(hrefs).toContain("/settings/remote-access")
    expect(hrefs).not.toContain("/settings/web-service")
  })

  it("keeps collaboration under General and the two Use pages together", () => {
    const labels = settingsNavItemsFor(ALL).map((item) => item.labelKey)
    const after = (label: (typeof labels)[number]) =>
      labels[labels.indexOf(label) + 1]
    expect(after("general")).toBe("collaboration")
    expect(after("quick_messages")).toBe("browser")
    expect(after("browser")).toBe("computer_use")
  })

  it("leaves MCP, Skills and Skill packs to the Harness page", () => {
    // They are sections of the workspace's Harness page now; the Settings
    // window has no page for them, nor for the addresses that led there.
    for (const remoteAccess of [true, false]) {
      const hrefs = settingsNavItemsFor({ remoteAccess }).map(
        (item) => item.href
      )
      for (const gone of [
        "/settings/mcp",
        "/settings/skills",
        "/settings/skill-packs",
        "/settings/experts",
        "/settings/science",
        "/settings/office-tools",
      ]) {
        expect(hrefs).not.toContain(gone)
      }
    }
  })

  it("keeps every page where Remote access is listed", () => {
    const labels = settingsNavItemsFor(ALL).map((item) => item.labelKey)
    expect(labels).toContain("remote_access")
    expect(labels).toContain("browser")
  })
})

describe("showsRemoteAccessNav", () => {
  it("lists the page where it can be managed", () => {
    remoteAccess.ui = true
    remoteAccess.embedded = false
    expect(showsRemoteAccessNav()).toBe(true)
  })

  it("lists it inside a relay's Shell, where the page is read-only", () => {
    remoteAccess.ui = false
    remoteAccess.embedded = true
    expect(showsRemoteAccessNav()).toBe(true)
  })

  it("hides it elsewhere (a remote workspace window)", () => {
    remoteAccess.ui = false
    remoteAccess.embedded = false
    expect(showsRemoteAccessNav()).toBe(false)
  })
})

describe("SettingsShell", () => {
  function renderShell() {
    return render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <SettingsShell>
          <p>page</p>
        </SettingsShell>
      </NextIntlClientProvider>
    )
  }

  it("is the desktop window, whatever the address says", () => {
    // The phone UI opens Settings pages in its own tab now; an old
    // `?from=mobile` address gets the plain window, with no way back.
    for (const search of ["", "?from=mobile"]) {
      window.history.replaceState(null, "", `/settings/appearance${search}`)
      const { container, unmount } = renderShell()
      expect(screen.getByText("page")).toBeTruthy()
      expect(
        screen.queryByRole("button", { name: enMessages.Mobile.back })
      ).toBeNull()
      expect((container.firstElementChild as HTMLElement).className).toContain(
        "h-screen"
      )
      expect(
        screen.getByRole("button", {
          name: enMessages.SettingsShell.nav.appearance,
        })
      ).toHaveAttribute("aria-current", "page")
      unmount()
    }
  })
})
