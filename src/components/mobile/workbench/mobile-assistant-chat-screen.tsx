"use client"

import { useEffect, useRef } from "react"

import {
  PersonalAgentChromeActions,
  PersonalAgentPage,
  PersonalAgentPageTitle,
} from "@/components/personal-agent/personal-agent-page"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { useOptionalTerminalContext } from "@/contexts/terminal-context"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import type { MobileView } from "../mobile-location"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTerminalButton } from "../mobile-terminal-drawer"
import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
  MobileWorkbenchBar,
} from "./mobile-workbench-bar"

/**
 * An assistant's conversation, above the assistants tab: the assistants
 * page as it is — it already lays itself out for a phone (its panel a
 * drawer, its settings' navigation a select) — under ← back, its title
 * capsule (the roster, to switch without going back) and its buttons.
 *
 * The address says which assistant; arriving on one (a reload, a link, a
 * row in the list beside it) shows it. Switching in the capsule keeps this
 * screen — the address follows.
 */
export function MobileAssistantChatScreen({
  view,
}: {
  view: Extract<MobileView, { v: "bot" }>
}) {
  const nav = useMobileNavigator()
  const viewBot = usePersonalAgentUi((s) => s.viewBot)
  // The terminal's sheet over it: what it says meanwhile is not seen.
  const terminalOpen = useOptionalTerminalContext()?.isOpen ?? false

  // The address's assistant: on arriving, and whenever the address names
  // another — a row picked in the list beside this screen, or back and
  // forward. The store follows the address here, the address the store
  // below; each writes only what differs, so neither echoes the other.
  useEffect(() => {
    const ui = usePersonalAgentUi.getState()
    if (ui.viewBot !== view.id) ui.setViewBot(view.id)
  }, [view.id])

  // The capsule switched assistants: the address says so. Not on arriving,
  // when the store still holds the one shown before.
  const { replace } = nav
  const arrived = useRef(false)
  useEffect(() => {
    if (!arrived.current) {
      arrived.current = true
      return
    }
    if (viewBot !== view.id) replace({ v: "bot", id: viewBot })
    // Following the store, not the address.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [viewBot])

  return (
    <>
      <MobileWorkbenchBar
        onBack={nav.back}
        title={<PersonalAgentPageTitle />}
        actions={
          <>
            <MobileTerminalButton
              className={MOBILE_CHROME_BUTTON}
              iconClassName={MOBILE_CHROME_ICON}
            />
            <PersonalAgentChromeActions
              buttonClassName={MOBILE_CHROME_BUTTON}
              iconClassName={MOBILE_CHROME_ICON}
            />
          </>
        }
      />
      <div className="min-h-0 flex-1">
        <OverlayHostHiddenProvider hidden={terminalOpen}>
          <PersonalAgentPage />
        </OverlayHostHiddenProvider>
      </div>
    </>
  )
}
