"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { PersonalAgentRoster } from "@/components/personal-agent/roster"
import {
  AssistantsSectionActions,
  useSidebarRosterDialogs,
} from "@/components/personal-agent/sidebar-assistants"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { ScrollArea } from "@/components/ui/scroll-area"
import { usePrimaryAgent } from "@/contexts/personal-agent-context"
import type { RosterEntry } from "@/lib/types"

import {
  useMobileLocationSelect,
  useMobileNavActions,
} from "../mobile-navigator"
import { MOBILE_ICON } from "../mobile-metrics"
import { MOBILE_HEADER_BUTTON, MobileTabHeader } from "../mobile-tab-header"
import { MobileTerminalButton } from "../mobile-terminal-drawer"

/**
 * The assistants tab: the roster as a page of its own — the primary on top,
 * large (a tap on its face opens its conversation); the others in the sidebar's groups —
 * with the sidebar's filter and "new assistant" in the header. An assistant
 * opens its conversation on a screen above the tab (`{ v: "bot" }`), which
 * has no tab bar.
 */
export function MobileAssistantScreen() {
  const t = useTranslations("Mobile")
  // The moves alone, and the one thing of the place it marks: kept behind
  // another tab, it does not render again on every navigation.
  const { push } = useMobileNavActions()
  const botShown = useMobileLocationSelect(({ view }) => view?.v === "bot")
  const { snapshot } = usePrimaryAgent()
  const readOnly = snapshot != null && snapshot.status.engine !== "here"
  // A new one opens its conversation (through the route, as the sidebar's).
  const dialogs = useSidebarRosterDialogs()
  // Kept, hidden, behind another tab: the filter's menu portals to the
  // page's body, where hiding this tab does not reach.
  const hidden = useOverlayHostHidden()
  const onPick = useCallback(
    (entry?: RosterEntry) =>
      push({
        v: "bot",
        id: entry == null || entry.kind === "primary" ? null : entry.id,
      }),
    [push]
  )
  return (
    <>
      <MobileTabHeader
        title={t("tabs.assistant")}
        actions={
          <>
            <MobileTerminalButton />
            {hidden ? null : (
              <AssistantsSectionActions
                dialogs={dialogs.api}
                className={MOBILE_HEADER_BUTTON}
                iconClassName={MOBILE_ICON}
              />
            )}
          </>
        }
      />
      <ScrollArea className="min-h-0 flex-1">
        <div className="pb-[var(--mobile-tabbar-inset,1rem)]">
          <PersonalAgentRoster
            variant="page"
            readOnly={readOnly}
            dialogs={dialogs.api}
            // Its conversation beside the list (a wide screen): marked in it.
            active={botShown}
            onPick={onPick}
          />
        </div>
      </ScrollArea>
      {dialogs.node}
    </>
  )
}
