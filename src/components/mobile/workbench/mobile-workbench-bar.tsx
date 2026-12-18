"use client"

import type { ReactNode } from "react"
import { ChevronLeft } from "lucide-react"
import { useTranslations } from "next-intl"

import { WorkbenchTitleBackHidden } from "@/components/workbench/workbench-page-title"

/** The chrome buttons' metrics in a phone header (`WorkbenchChromeActionsProps`). */
export const MOBILE_CHROME_BUTTON =
  "size-10 shrink-0 rounded-full text-muted-foreground hover:bg-muted active:bg-muted"
export const MOBILE_CHROME_ICON = "size-5"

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
  return (
    <header className="flex h-12 shrink-0 items-center gap-1 border-b border-border/60 px-2">
      {onBack ? (
        <button
          type="button"
          onClick={onBack}
          aria-label={t("back")}
          className="inline-flex size-10 shrink-0 items-center justify-center rounded-full text-foreground hover:bg-muted active:bg-muted"
        >
          <ChevronLeft className="size-5 rtl:rotate-180" aria-hidden />
        </button>
      ) : null}
      <div className="flex min-w-0 flex-1 items-center overflow-hidden">
        <WorkbenchTitleBackHidden>{title}</WorkbenchTitleBackHidden>
      </div>
      {actions ? (
        <div className="flex shrink-0 items-center gap-0.5">{actions}</div>
      ) : null}
    </header>
  )
}
