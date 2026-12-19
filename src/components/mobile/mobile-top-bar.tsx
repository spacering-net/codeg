"use client"

import type { ReactNode } from "react"
import { ArrowLeft } from "lucide-react"
import { useTranslations } from "next-intl"

import { cn } from "@/lib/utils"

import { MobileListToggle, useMobileDetailPane } from "./mobile-detail-pane"
import {
  MOBILE_HEADER_ROW,
  MOBILE_ICON_BUTTON,
  MOBILE_BACK_ICON,
  MOBILE_HEADER_TITLE_START,
} from "./mobile-metrics"

/**
 * A phone screen's header: ← back (on a pushed screen), the title — two lines
 * with `subtitle` — and actions at the end. The shell has already put it
 * below the status bar's safe area.
 */
export function MobileTopBar({
  title,
  subtitle,
  onBack,
  actions,
  className,
}: {
  title: ReactNode
  subtitle?: ReactNode
  onBack?: () => void
  actions?: ReactNode
  className?: string
}) {
  const t = useTranslations("Mobile")
  // Beside its list: the list's switch where ← is.
  const pane = useMobileDetailPane()
  return (
    <header
      className={cn(
        "flex shrink-0 items-center gap-1 border-b border-border/60",
        MOBILE_HEADER_ROW,
        className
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
      {/* Without a back button, the title on the gutter. */}
      <div
        className={cn("min-w-0 flex-1", !onBack && MOBILE_HEADER_TITLE_START)}
      >
        <h1 className="truncate text-[0.9375rem] font-semibold leading-tight">
          {title}
        </h1>
        {subtitle ? (
          <p className="truncate text-xs leading-tight text-muted-foreground">
            {subtitle}
          </p>
        ) : null}
      </div>
      {actions ? (
        <div className="flex shrink-0 items-center gap-0.5">{actions}</div>
      ) : null}
    </header>
  )
}
