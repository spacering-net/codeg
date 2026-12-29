import { readdirSync, existsSync } from "node:fs"
import path from "node:path"
import { beforeEach, describe, expect, it, vi } from "vitest"

const remoteAccess = vi.hoisted(() => ({ ui: true, embedded: false }))
vi.mock("@/lib/remote-access/use-remote-access", () => ({
  hasRemoteAccessUi: () => remoteAccess.ui,
}))
vi.mock("@/lib/relay/embedded", () => ({
  isRelayEmbedded: () => remoteAccess.embedded,
  isReachedThroughRelay: () => remoteAccess.embedded,
}))

import { PHONE_SECTION_RENDERERS } from "@/components/mobile/settings/mobile-settings-sections"

import {
  PHONE_SETTINGS_GROUPS,
  SETTINGS_CATALOG,
  desktopSettingsNav,
  phoneSettingsGroup,
  phoneSettingsSectionOf,
} from "./settings-catalog"

/**
 * The one list of Settings pages against everything derived from it, so the
 * desktop window and the phone's Settings tab cannot drift apart (AGENTS.md,
 * "two UIs").
 */

const SETTINGS_APP_DIR = path.resolve(__dirname, "../../app/settings")

beforeEach(() => {
  remoteAccess.ui = true
  remoteAccess.embedded = false
})

describe("settings catalog", () => {
  it("has a page for every entry, and an entry for every page", () => {
    const pages = readdirSync(SETTINGS_APP_DIR, { withFileTypes: true })
      .filter(
        (d) =>
          d.isDirectory() &&
          existsSync(path.join(SETTINGS_APP_DIR, d.name, "page.tsx"))
      )
      .map((d) => `/settings/${d.name}`)
      .sort()
    const hrefs = SETTINGS_CATALOG.map((entry) => entry.href).sort()
    expect(hrefs).toEqual(pages)
    for (const entry of SETTINGS_CATALOG) {
      expect(entry.href).toBe(`/settings/${entry.id}`)
    }
  })

  it("gives every phone page a renderer and exactly one group", () => {
    const onPhone = SETTINGS_CATALOG.filter((entry) => entry.phone !== false)
    expect(Object.keys(PHONE_SECTION_RENDERERS).sort()).toEqual(
      onPhone.map((entry) => entry.id).sort()
    )
    // Every phone page in exactly one group, each group's places distinct.
    const listed = PHONE_SETTINGS_GROUPS.flatMap((group) =>
      phoneSettingsGroup(group).map((entry) => entry.id)
    )
    expect(new Set(listed).size).toBe(listed.length)
    expect([...listed].sort()).toEqual(onPhone.map((entry) => entry.id).sort())
    for (const group of PHONE_SETTINGS_GROUPS) {
      const orders = phoneSettingsGroup(group).map((entry) => entry.phone.order)
      expect(new Set(orders).size).toBe(orders.length)
    }
  })

  it("lists the phone groups in the order the tab shows them", () => {
    const ids = (group: (typeof PHONE_SETTINGS_GROUPS)[number]) =>
      phoneSettingsGroup(group).map((entry) => entry.id)
    expect(ids("agentsModels")).toEqual([
      "agents",
      "model-providers",
      "collaboration",
      "quick-messages",
      "chat-channels",
    ])
    expect(ids("preferences")).toEqual([
      "appearance",
      "general",
      "version-control",
      "browser",
      "computer-use",
      "voice",
    ])
    expect(ids("system")).toEqual(["remote-access", "system", "logs"])
  })

  it("leaves only the keyboard shortcuts off the phone", () => {
    // A page added with `phone: false` must be added here on purpose.
    expect(
      SETTINGS_CATALOG.filter((entry) => entry.phone === false).map(
        (entry) => entry.id
      )
    ).toEqual(["shortcuts"])
  })

  it("hides Remote access in both UIs where it is not listed", () => {
    remoteAccess.ui = false
    remoteAccess.embedded = false
    expect(desktopSettingsNav().map((e) => e.id)).not.toContain("remote-access")
    expect(phoneSettingsGroup("system").map((e) => e.id)).not.toContain(
      "remote-access"
    )
    expect(phoneSettingsSectionOf("remote-access")).toBeNull()

    remoteAccess.ui = true
    expect(phoneSettingsGroup("system").map((e) => e.id)).toContain(
      "remote-access"
    )
    expect(phoneSettingsSectionOf("remote-access")).toBe("remote-access")
  })

  it("does not take a page the phone leaves out, or one it does not know", () => {
    expect(phoneSettingsSectionOf("shortcuts")).toBeNull()
    expect(phoneSettingsSectionOf("nope")).toBeNull()
    expect(phoneSettingsSectionOf(null)).toBeNull()
    expect(phoneSettingsSectionOf("agents")).toBe("agents")
  })
})
