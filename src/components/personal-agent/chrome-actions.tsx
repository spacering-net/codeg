"use client"

/**
 * The personal agent's buttons in the window's top-right chrome, left of
 * the window's own settings gear: the search through what was said (the
 * time machine), the settings every assistant shares, then the side panel's
 * toggle, nearest the edge the panel opens at — not while
 * a page is over the conversation, the panel standing aside for it. What
 * acts on one assistant (its session, compacting, a new session, stopping
 * everything) is on the panel, by its face (`AgentMenu`). One button more
 * than the chrome keeps room for (`RIGHT_CHROME_CLUSTER`): `RightEdgeChrome`
 * widens for it.
 */

import { useTranslations } from "next-intl"
import { PanelRight, Settings2 } from "lucide-react"

import { Button } from "@/components/ui/button"
import type { WorkbenchChromeActionsProps } from "@/components/workbench/workbench-content"
import { usePersonalAgent } from "@/contexts/personal-agent-context"
import { usePersonalAgentRoster } from "@/stores/personal-agent-roster-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import { HistorySearchButton } from "./history-search"

export function PersonalAgentChromeActions({
  buttonClassName,
  iconClassName,
}: WorkbenchChromeActionsProps) {
  const t = useTranslations("PersonalAgent.menu")
  const { snapshot } = usePersonalAgent()
  const auxOpen = usePersonalAgentUi((s) => s.auxOpen)
  const toggleAux = usePersonalAgentUi((s) => s.toggleAux)
  const settingsOpen = usePersonalAgentUi((s) => s.settings != null)
  const pageOver = usePersonalAgentUi(
    (s) => s.settings != null || s.botPage != null
  )
  // The time machine (8.2) reads only what is indexed, and nothing is until
  // the primary is set up: not on a converted assistant's page before then.
  const primarySetUp = usePersonalAgentRoster(
    (s) => s.entries?.some((e) => e.kind === "primary") ?? false
  )
  const configured = snapshot?.agent != null
  const panelLabel = auxOpen ? t("hidePanel") : t("showPanel")
  return (
    <>
      {primarySetUp ? (
        <HistorySearchButton
          buttonClassName={buttonClassName}
          iconClassName={iconClassName}
        />
      ) : null}
      {/* Pressed while they are open: pressed again, back to the
          conversation. */}
      <Button
        variant="ghost"
        size="icon"
        className={buttonClassName}
        onClick={() => {
          const ui = usePersonalAgentUi.getState()
          if (settingsOpen) ui.showConversation()
          else ui.openSettings()
        }}
        title={t("settings")}
        aria-label={t("settings")}
        aria-pressed={settingsOpen}
        data-pa-chrome-settings
      >
        <Settings2 className={iconClassName} />
      </Button>
      {configured && !pageOver ? (
        <Button
          variant="ghost"
          size="icon"
          className={buttonClassName}
          onClick={toggleAux}
          title={panelLabel}
          aria-label={panelLabel}
          aria-pressed={auxOpen}
        >
          <PanelRight className={iconClassName} />
        </Button>
      ) : null}
    </>
  )
}
