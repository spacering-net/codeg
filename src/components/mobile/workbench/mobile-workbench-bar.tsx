"use client"

import type { ReactNode } from "react"
import { ArrowLeft } from "lucide-react"
import { useTranslations } from "next-intl"

import { WorkbenchTitleBackHidden } from "@/components/workbench/workbench-page-title"
import { cn } from "@/lib/utils"

import { MobileListToggle, useMobileDetailPane } from "../mobile-detail-pane"
import {
  MOBILE_HEADER_ROW,
  MOBILE_ICON_BUTTON,
  MOBILE_BACK_ICON,
  MOBILE_HEADER_TITLE_START,
  MOBILE_ICON,
} from "../mobile-metrics"

/** The chrome buttons' metrics in a phone header (`WorkbenchChromeActionsProps`):
 *  the look of its back button (`MOBILE_ICON_BUTTON`). */
export const MOBILE_CHROME_BUTTON =
  "size-10 shrink-0 rounded-full text-foreground hover:bg-muted active:bg-muted dark:hover:bg-muted"
export const MOBILE_CHROME_ICON = MOBILE_ICON

/**
 * A workbench page's header on the phone: ← back on a pushed screen, the
 * page's own title (its breadcrumb, without the desktop's way back to the
 * conversations — the stack's back is that), and the buttons the desktop
 * keeps in the window's top-right corner.
 */
export function MobileWorkbenchBar({
  title,
  actions,
  onBack,
}: {
  title: ReactNode
  actions?: ReactNode
  onBack?: () => void
}) {
  const t = useTranslations("Mobile")
  // Beside its list: the list's switch where ← is.
  const pane = useMobileDetailPane()
  return (
    <header
      className={cn(
        "flex shrink-0 items-center gap-1 border-b border-border/60",
        MOBILE_HEADER_ROW
      )}
    >
      {pane && onBack ? (
        <MobileListToggle pane={pane} />
      ) : onBack ? (
        <button
          type="button"
          onClick={onBack}
          aria-label={t("back")}
          className={MOBILE_ICON_BUTTON}
        >
          <ArrowLeft className={MOBILE_BACK_ICON} aria-hidden />
        </button>
      ) : null}
      <div
        className={cn(
          "flex min-w-0 flex-1 items-center overflow-hidden",
          !onBack && MOBILE_HEADER_TITLE_START
        )}
      >
        <WorkbenchTitleBackHidden>{title}</WorkbenchTitleBackHidden>
      </div>
      {actions ? (
        <div className="flex shrink-0 items-center gap-0.5">{actions}</div>
      ) : null}
    </header>
  )
}
