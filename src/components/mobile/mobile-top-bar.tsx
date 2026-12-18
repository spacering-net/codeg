"use client"

import type { ReactNode } from "react"
import { ChevronLeft } from "lucide-react"
import { useTranslations } from "next-intl"

import { cn } from "@/lib/utils"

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
  return (
    <header
      className={cn(
        "flex h-12 shrink-0 items-center gap-1 border-b border-border/60 px-2",
        className
      )}
    >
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
      <div className={cn("min-w-0 flex-1", !onBack && "ps-2")}>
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
