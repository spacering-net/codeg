"use client"

import { useId, type ReactNode } from "react"
import { ChevronRight } from "lucide-react"

import { cn } from "@/lib/utils"

import type { AgentSettingsSectionId } from "./registry"

export interface AgentSettingsSectionProps {
  id: AgentSettingsSectionId
  title: ReactNode
  /** What it holds has its own heading: the section adds none. */
  ownHeading?: boolean
  /** Folds: the title becomes the toggle and the body shows only while
   *  `open`. */
  collapsible?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  children?: ReactNode
  className?: string
}

/**
 * One section of an agent's detail page, under its title. A folded section
 * renders nothing of its body, so what it holds is only in the page while
 * the user has it open.
 */
export function AgentSettingsSection({
  id,
  title,
  ownHeading = false,
  collapsible = false,
  open = true,
  onOpenChange,
  children,
  className,
}: AgentSettingsSectionProps) {
  const headingId = useId()
  const bodyId = useId()
  if (ownHeading) {
    return (
      <section data-agent-section={id} className={className}>
        {children}
      </section>
    )
  }
  const shown = !collapsible || open
  return (
    <section
      data-agent-section={id}
      aria-labelledby={headingId}
      className={cn("space-y-3", className)}
    >
      <h4
        id={headingId}
        className="text-xs font-semibold uppercase tracking-wide text-muted-foreground"
      >
        {collapsible ? (
          <button
            type="button"
            aria-expanded={open}
            aria-controls={open ? bodyId : undefined}
            className="flex items-center gap-1 uppercase tracking-wide hover:text-foreground"
            onClick={() => onOpenChange?.(!open)}
          >
            <ChevronRight
              aria-hidden="true"
              className={cn(
                "h-3.5 w-3.5 transition-transform rtl:rotate-180",
                open && "rotate-90 rtl:rotate-90"
              )}
            />
            {title}
          </button>
        ) : (
          title
        )}
      </h4>
      {shown ? (
        <div id={bodyId} className="space-y-3">
          {children}
        </div>
      ) : null}
    </section>
  )
}
