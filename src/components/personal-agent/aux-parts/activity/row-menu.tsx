"use client"

/** A row's "More" (C1): what is done with it — what it opens, its details
 *  shown or hidden, its own buttons, [Stop], [Ignore] — in a bubble off one
 *  button at its end, each a line of it. The buttons are the row's own,
 *  drawn as the bubble's lines, and kept drawn while it is closed;
 *  pressing one closes it, but for one that opens a menu of its own (a
 *  snooze's times). */

import { useState, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { useTranslations } from "next-intl"
import { ArrowUpRight, ChevronDown, MoreHorizontal } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { cn } from "@/lib/utils"

/** The row's buttons as the bubble's lines: full width, words at the
 *  start, no surface but when hovered; its main one in the accent's
 *  colour, a stop red. */
const LINES = cn(
  "flex min-w-0 flex-col items-stretch gap-0.5",
  "[&_[data-variant]]:ms-0 [&_[data-variant]]:h-8 [&_[data-variant]]:w-full [&_[data-variant]]:justify-start [&_[data-variant]]:gap-2 [&_[data-variant]]:rounded-lg [&_[data-variant]]:border-transparent [&_[data-variant]]:bg-transparent [&_[data-variant]]:px-2 [&_[data-variant]]:text-sm [&_[data-variant]]:font-normal [&_[data-variant]]:text-foreground",
  "[&_[data-variant]:hover]:bg-muted [&_[data-variant][data-state=open]]:bg-muted",
  "[&_[data-variant]_svg]:text-muted-foreground",
  "[&_[data-variant][data-variant=default]]:font-medium [&_[data-variant][data-variant=default]]:text-primary",
  "[&_[data-variant][data-pa-row-stop]]:text-red-600 [&_[data-variant][data-pa-task-act=stop]]:text-red-600 dark:[&_[data-variant][data-pa-row-stop]]:text-red-400 dark:[&_[data-variant][data-pa-task-act=stop]]:text-red-400"
)

export function RowMenu({
  open: openThing,
  openLabel,
  toggle,
  toggleLabel,
  expanded,
  dismiss,
  children,
}: {
  /** What it opens — its session, its task, its card. */
  open?: (() => void) | null
  openLabel?: string
  /** Shows or hides its details in place. */
  toggle?: (() => void) | null
  toggleLabel?: string
  expanded?: boolean
  /** Its [Ignore], last, apart. */
  dismiss?: ReactNode
  /** Its own buttons. */
  children?: ReactNode
}) {
  const t = useTranslations("PersonalAgent.feed")
  const tt = useTranslations("PersonalAgent.today")
  const [shown, setShown] = useState(false)
  // Its lines drawn all the time, into a node of its own that the bubble
  // takes in while open: a press still under way when it closes (a [Stop]
  // waiting on its answer) keeps its button off when it opens again.
  const [host] = useState(() =>
    typeof document === "undefined" ? null : document.createElement("div")
  )
  const rest = children != null && children !== false
  const lines = (
    <div
      className={LINES}
      onClick={(e) => {
        // Done with: closed. A button that opens a menu of its own keeps
        // it open under that menu; a line of that menu closes it; one that
        // is off does nothing.
        const hit = (e.target as Element).closest("button, [role=menuitem]")
        if (
          hit &&
          !hit.hasAttribute("aria-haspopup") &&
          !hit.matches(":disabled, [aria-disabled=true]")
        )
          setShown(false)
      }}
    >
      {openThing ? (
        <Button size="xs" variant="ghost" onClick={openThing}>
          <ArrowUpRight aria-hidden className="rtl:-scale-x-100" />
          {openLabel ?? tt("open")}
        </Button>
      ) : null}
      {toggle ? (
        <Button
          size="xs"
          variant="ghost"
          onClick={toggle}
          aria-expanded={expanded}
          data-pa-row-menu-toggle
        >
          <ChevronDown aria-hidden className={cn(expanded && "rotate-180")} />
          {toggleLabel}
        </Button>
      ) : null}
      {children}
      {dismiss ? (
        <>
          {openThing || toggle || rest ? (
            <div role="separator" className="mx-1 my-1 h-px bg-border" />
          ) : null}
          {dismiss}
        </>
      ) : null}
    </div>
  )
  return (
    <Popover open={shown} onOpenChange={setShown}>
      <PopoverTrigger asChild>
        <Button
          size="icon-xs"
          variant="ghost"
          className="text-muted-foreground hover:text-foreground"
          aria-label={t("more")}
          title={t("more")}
          data-pa-row-menu
        >
          <MoreHorizontal aria-hidden className="size-4" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        className="w-auto max-w-72 min-w-40 gap-0 p-1"
        data-pa-row-menu-items
        onInteractOutside={(e) => {
          // A menu one of its lines opened (a snooze's times) is drawn
          // apart from it: going into it is not leaving it.
          if (host?.querySelector("[aria-haspopup][aria-expanded=true]"))
            e.preventDefault()
        }}
      >
        {host ? (
          <div
            ref={(el) => {
              if (el && host.parentNode !== el) el.appendChild(host)
            }}
          />
        ) : (
          lines
        )}
      </PopoverContent>
      {host ? createPortal(lines, host) : null}
    </Popover>
  )
}
