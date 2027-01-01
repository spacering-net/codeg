import { act, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ terminalOpen: false }))
vi.mock("@/components/personal-agent/personal-agent-page", async () => {
  const { useOverlayHostHidden } =
    await import("@/components/ui/overlay-host-hidden")
  return {
    PersonalAgentPage: () => (
      <div data-testid="page" data-covered={String(useOverlayHostHidden())} />
    ),
    PersonalAgentPageTitle: () => null,
    PersonalAgentChromeActions: () => null,
  }
})
vi.mock("@/contexts/terminal-context", () => ({
  useOptionalTerminalContext: () => ({
    isOpen: h.terminalOpen,
    tabs: [],
    exitedTerminals: new Set(),
  }),
}))

import enMessages from "@/i18n/messages/en.json"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import {
  useMobileNavigator,
  MobileNavigatorProvider,
} from "../mobile-navigator"
import { MobileAssistantChatScreen } from "./mobile-assistant-chat-screen"

function Screen() {
  const { view } = useMobileNavigator().location
  return view?.v === "bot" ? <MobileAssistantChatScreen view={view} /> : null
}

function go(search: string) {
  act(() => {
    window.history.replaceState(null, "", `/mobile${search}`)
    window.dispatchEvent(new PopStateEvent("popstate"))
  })
}

beforeEach(() => {
  h.terminalOpen = false
  act(() => usePersonalAgentUi.getState().setViewBot(null))
  window.history.replaceState(null, "", "/mobile?tab=assistant&v=bot&id=3")
})

describe("MobileAssistantChatScreen", () => {
  it.each([false, true])(
    "is seen unless the terminal's sheet is over it (%s)",
    (terminalOpen) => {
      h.terminalOpen = terminalOpen
      render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <MobileNavigatorProvider>
            <Screen />
          </MobileNavigatorProvider>
        </NextIntlClientProvider>
      )
      expect(screen.getByTestId("page").dataset.covered).toBe(
        String(terminalOpen)
      )
    }
  )

  it("follows the address to another assistant, and the address the capsule", () => {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <MobileNavigatorProvider>
          <Screen />
        </MobileNavigatorProvider>
      </NextIntlClientProvider>
    )
    expect(usePersonalAgentUi.getState().viewBot).toBe(3)
    // A row picked in the list beside it.
    go("?tab=assistant&v=bot&id=4")
    expect(usePersonalAgentUi.getState().viewBot).toBe(4)
    expect(window.location.search).toBe("?tab=assistant&v=bot&id=4")
    // The capsule's pick.
    act(() => usePersonalAgentUi.getState().setViewBot(9))
    expect(window.location.search).toBe("?tab=assistant&v=bot&id=9")
    // The primary.
    act(() => usePersonalAgentUi.getState().setViewBot(null))
    expect(window.location.search).toBe("?tab=assistant&v=bot")
  })
})
