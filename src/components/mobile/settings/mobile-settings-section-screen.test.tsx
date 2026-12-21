import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { PhoneSettingsSectionProps } from "./mobile-settings-sections"

const h = vi.hoisted(() => ({ agentMounts: 0 }))

// The pages' own tests cover them; here only how the screen hosts them: a
// plain page under the screen's header, and one that draws its own.
vi.mock("./mobile-settings-sections", async () => {
  const { useEffect } = await import("react")
  function Logs() {
    return <p>logs-page</p>
  }
  function Agents({ sub, openSub, replaceSub }: PhoneSettingsSectionProps) {
    useEffect(() => {
      h.agentMounts += 1
    }, [])
    return (
      <>
        <p>{`agents:${sub ?? "list"}`}</p>
        <button type="button" onClick={() => openSub("codex")}>
          open-codex
        </button>
        <button type="button" onClick={() => replaceSub(null)}>
          to-list
        </button>
      </>
    )
  }
  return {
    PHONE_SECTION_RENDERERS: {
      logs: { component: Logs },
      agents: { component: Agents, ownsChrome: true },
    },
  }
})

import enMessages from "@/i18n/messages/en.json"

import {
  MobileNavigatorProvider,
  useMobileNavigator,
} from "../mobile-navigator"
import { MobileSettingsSectionScreen } from "./mobile-settings-section-screen"

const address = () => `${window.location.pathname}${window.location.search}`

/** The screen for the address's Settings page, as the shell pushes it. */
function Pushed() {
  const { view } = useMobileNavigator().location
  return view?.v === "settings" ? (
    <MobileSettingsSectionScreen view={view} />
  ) : null
}

function renderAt(search: string) {
  window.history.replaceState(null, "", `/mobile${search}`)
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <Pushed />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  h.agentMounts = 0
})

describe("MobileSettingsSectionScreen", () => {
  it("draws a page under ← and its name, and goes back to the tab", () => {
    renderAt("?tab=settings&v=settings&s=logs")
    expect(
      screen.getByRole("heading", { name: enMessages.SettingsShell.nav.logs })
    ).toBeTruthy()
    expect(screen.getByText("logs-page")).toBeTruthy()
    fireEvent.click(
      screen.getByRole("button", { name: enMessages.Mobile.back })
    )
    // Opened cold: back is the tab root, in place.
    expect(address()).toBe("/mobile?tab=settings")
    expect(screen.queryByText("logs-page")).toBeNull()
  })

  it("leaves the header to a page that draws its own", () => {
    renderAt("?tab=settings&v=settings&s=agents")
    expect(screen.getByText("agents:list")).toBeTruthy()
    expect(
      screen.queryByRole("heading", {
        name: enMessages.SettingsShell.nav.agents,
      })
    ).toBeNull()
  })

  it("drills in as a new entry over the same page instance", () => {
    renderAt("?tab=settings&v=settings&s=agents")
    const length = window.history.length
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "open-codex" }))
    })
    expect(address()).toBe("/mobile?tab=settings&v=settings&s=agents&sub=codex")
    expect(window.history.length).toBe(length + 1)
    expect(screen.getByText("agents:codex")).toBeTruthy()
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "to-list" }))
    })
    expect(address()).toBe("/mobile?tab=settings&v=settings&s=agents")
    expect(window.history.length).toBe(length + 1)
    expect(screen.getByText("agents:list")).toBeTruthy()
    // What the page holds outlives its drill-down.
    expect(h.agentMounts).toBe(1)
  })
})
