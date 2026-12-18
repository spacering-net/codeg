"use client"

import {
  PersonalAgentChromeActions,
  PersonalAgentPage,
  PersonalAgentPageTitle,
} from "@/components/personal-agent/personal-agent-page"

import {
  MOBILE_CHROME_BUTTON,
  MOBILE_CHROME_ICON,
  MobileWorkbenchBar,
} from "./mobile-workbench-bar"

/**
 * The third tab (plan §6.4): the assistants page as it is — it already lays
 * itself out for a phone (its panel a drawer, its settings' navigation a
 * select) — under its own title capsule (the roster to switch assistants)
 * and buttons.
 */
export function MobileAssistantScreen() {
  return (
    <>
      <MobileWorkbenchBar
        title={<PersonalAgentPageTitle />}
        actions={
          <PersonalAgentChromeActions
            buttonClassName={MOBILE_CHROME_BUTTON}
            iconClassName={MOBILE_CHROME_ICON}
          />
        }
      />
      <div className="min-h-0 flex-1">
        <PersonalAgentPage />
      </div>
    </>
  )
}
