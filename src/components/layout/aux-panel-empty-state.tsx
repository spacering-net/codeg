"use client"

import type { ReactNode } from "react"
import type { LucideIcon } from "lucide-react"
import { cn } from "@/lib/utils"

/**
 * The aux panel's empty-state page: the tab's own glyph, large and faint, a
 * title saying what is missing, an optional hint, and optional actions out of
 * it. Takes the whole body under the tab's header band, so a tab with nothing
 * to list shows this rather than a filter row or a toolbar over a blank list.
 *
 * Sizes itself both ways: `flex-1` under a flex column (a tab body with a
 * header above it), `h-full` anywhere else.
 */
export function AuxPanelEmptyState({
  icon: Icon,
  title,
  hint,
  action,
  className,
}: {
  icon: LucideIcon
  title: ReactNode
  hint?: ReactNode
  action?: ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        "flex h-full min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6 text-center",
        className
      )}
    >
      <Icon className="size-8 text-muted-foreground/40" aria-hidden />
      <div className="flex max-w-xs flex-col gap-1">
        <p className="text-sm font-medium">{title}</p>
        {hint != null ? (
          <p className="text-balance text-xs text-muted-foreground">{hint}</p>
        ) : null}
      </div>
      {action != null ? (
        <div className="flex flex-wrap items-center justify-center gap-2">
          {action}
        </div>
      ) : null}
    </div>
  )
}
