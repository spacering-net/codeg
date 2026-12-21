"use client"

import { createContext, useContext } from "react"
import { PanelLeftClose, PanelLeftOpen } from "lucide-react"
import { useTranslations } from "next-intl"

import { MOBILE_ICON, MOBILE_ICON_BUTTON } from "./mobile-metrics"

/** A screen shown beside its tab's list: the list can be put away. */
export interface MobileDetailPane {
  listHidden: boolean
  toggleList: () => void
}

const MobileDetailPaneContext = createContext<MobileDetailPane | null>(null)

/** Around the screens shown beside a tab's list (side by side, not over
 *  the tasks). Their headers' ← becomes the list's switch: the list is
 *  right there, nothing to go back to. */
export const MobileDetailPaneProvider = MobileDetailPaneContext.Provider

export function useMobileDetailPane(): MobileDetailPane | null {
  return useContext(MobileDetailPaneContext)
}

/** Shows or hides the list beside the screen — where a phone's ← is. */
export function MobileListToggle({ pane }: { pane: MobileDetailPane }) {
  const t = useTranslations("Mobile.split")
  const Icon = pane.listHidden ? PanelLeftOpen : PanelLeftClose
  return (
    <button
      type="button"
      onClick={pane.toggleList}
      aria-label={pane.listHidden ? t("showList") : t("hideList")}
      aria-pressed={!pane.listHidden}
      className={MOBILE_ICON_BUTTON}
    >
      <Icon className={`${MOBILE_ICON} rtl:-scale-x-100`} aria-hidden />
    </button>
  )
}
