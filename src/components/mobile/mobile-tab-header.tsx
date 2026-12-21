"use client"

import type { ReactNode } from "react"

import { cn } from "@/lib/utils"

import { MOBILE_ICON_BUTTON } from "./mobile-metrics"

/** A round icon button in a phone header (`mobile-metrics`). */
export const MOBILE_HEADER_BUTTON = MOBILE_ICON_BUTTON

/**
 * A tab root's header: its large title — or what stands in for it, a
 * switcher — with the tab's buttons at the end, and whatever the tab keeps
 * under the title (a filter bar). A pushed screen has `MobileTopBar`
 * instead.
 */
export function MobileTabHeader({
  title,
  actions,
  children,
  className,
}: {
  title: ReactNode
  actions?: ReactNode
  children?: ReactNode
  className?: string
}) {
  return (
    <header className={cn("shrink-0", className)}>
      {/* The title on the gutter, the buttons' glyphs ending on it
          (`mobile-metrics`). */}
      <div className="flex min-h-13 items-center gap-1 ps-4 pe-1">
        <div className="min-w-0 flex-1">
          {typeof title === "string" ? (
            <h1 className="truncate text-[1.75rem] leading-tight font-bold tracking-tight">
              {title}
            </h1>
          ) : (
            title
          )}
        </div>
        {actions ? (
          <div className="flex shrink-0 items-center">{actions}</div>
        ) : null}
      </div>
      {children}
    </header>
  )
}
