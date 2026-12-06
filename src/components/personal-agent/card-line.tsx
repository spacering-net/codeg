"use client"

/**
 * A card drawn as a line in the middle of the list, light, as the lines
 * between assistants are (`ExchangeRow`): what it is in a few words — a
 * follow-up that guided the work, what a check found, news of work whose
 * own card is above — the card itself in a bubble over the line a click
 * away. Its work's own card says where the work stands; the line keeps the
 * conversation clear of a second card of the same work.
 */

import { useState, type ReactNode } from "react"

import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { cn } from "@/lib/utils"

import { useEnterClass } from "./message-row"

export function CardLine({
  rowId,
  icon,
  label,
  trailing,
  unread = false,
  card,
  className,
  ...data
}: {
  /** The row it stands for: jumps to it land on the line. */
  rowId: number
  icon?: ReactNode
  label: string
  /** After the words, muted: where it stood, what a check found. */
  trailing?: ReactNode
  /** Not seen yet: a dot after it. */
  unread?: boolean
  /** The card, drawn in the bubble while it is open. */
  card: ReactNode
  className?: string
} & Record<`data-${string}`, string | boolean | undefined>) {
  const [open, setOpen] = useState(false)
  const enter = useEnterClass()
  return (
    <div
      data-row-id={rowId}
      data-pa-divider
      data-pa-card-line
      {...data}
      className={cn(
        "flex flex-col items-center py-2 select-none [[data-pa-row-first]>&:first-child]:pt-0",
        enter,
        className
      )}
    >
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            data-pa-card-line-open
            className="inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full px-2 py-0.5 text-xs text-muted-foreground transition-colors hover:bg-foreground/5 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none aria-expanded:bg-foreground/5 aria-expanded:text-foreground"
          >
            {icon}
            <span className="min-w-0 truncate">{label}</span>
            {trailing != null && trailing !== false ? (
              <span className="inline-flex shrink-0 items-center gap-1">
                <span aria-hidden>·</span>
                {trailing}
              </span>
            ) : null}
            {unread ? (
              <span
                aria-hidden
                data-pa-card-line-unread
                className="size-1.5 shrink-0 rounded-full bg-primary"
              />
            ) : null}
          </button>
        </PopoverTrigger>
        <PopoverContent
          // The card is the bubble: its own edge and corners, no frame of
          // the bubble's round it; as tall as there is room, then scrolled —
          // the card at its full height, not shrunk and cut off.
          className="max-h-(--radix-popover-content-available-height) w-[30rem] max-w-[calc(100vw-2rem)] gap-0 overflow-y-auto rounded-xl p-0 select-text [&>[data-pa-card-message]]:shrink-0 [&>[data-pa-card-message]]:rounded-none [&>[data-pa-card-message]]:border-0"
          collisionPadding={8}
          hideWhenDetached
          aria-describedby={undefined}
          aria-label={label}
          data-pa-card-line-sheet
        >
          {open ? card : null}
        </PopoverContent>
      </Popover>
    </div>
  )
}
