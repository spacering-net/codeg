import { describe, expect, it, vi } from "vitest"

const remoteAccess = vi.hoisted(() => ({ ui: true, embedded: false }))
vi.mock("@/lib/remote-access/use-remote-access", () => ({
  hasRemoteAccessUi: () => remoteAccess.ui,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => remoteAccess.embedded,
  isReachedThroughRelay: () => remoteAccess.embedded,
}))

import { settingsNavItemsFor, showsRemoteAccessNav } from "./settings-shell"

const ALL = { remoteAccess: true }

describe("settingsNavItemsFor", () => {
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
