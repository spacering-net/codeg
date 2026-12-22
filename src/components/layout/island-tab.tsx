"use client"

import type { ReactNode } from "react"
import { X } from "lucide-react"
import { cn } from "@/lib/utils"

/**
 * The row a lone seated tab sits in, on the canvas just above its island (the
 * sidebar's, the aux panel's, a full-page route's). The surrounding top strip
 * carries `island-strip` so the tab overlaps the island's top edge by a pixel
 * and its outline runs into the island's (globals.css).
 *
 * The tab stands where the conversation strip's first tab does — clear of the
 * island's rounded corner, so its feet land on the straight top edge — or, with
 * `end`, the same distance from the island's top-END corner.
 */
export function IslandTabStrip({
  end = false,
  className,
  children,
}: {
  end?: boolean
  className?: string
  children: ReactNode
}) {
  return (
    <div
      className={cn(
        "browser-tab-strip flex h-full min-w-0 items-stretch pt-1.5",
        end && "island-tab-strip-end",
        className
      )}
    >
      {children}
    </div>
  )
}

/**
 * A browser-style tab seated on the island below it, drawn exactly like the
 * active conversation / file tab (the island's fill, its outline, the reverse
 * feet — `browser-tab-*` in globals.css): the island's name or its tools, on
 * the island they belong to. Sized by its content; the content truncates when
 * the strip runs short.
 *
 * `onClose` adds the trailing ×, as on a conversation tab.
 */
export function IslandTab({
  children,
  onClose,
  closeLabel,
  className,
}: {
  children: ReactNode
  onClose?: () => void
  /** The close button's accessible name and tooltip. */
  closeLabel?: string
  className?: string
}) {
  return (
    <div
      data-island-tab=""
      data-active="true"
      className="browser-tab-item relative z-10 flex min-w-0 items-stretch"
    >
      <span aria-hidden className="browser-tab-seat" />
      {/* `pb-1.5` raises the content onto the strip's midline, as the
          conversation tabs' does (the strip's `pt-1.5` above it). */}
      <div
        className={cn(
          "browser-tab-content island-tab-content island-bg relative flex h-full min-w-0 items-center gap-1.5 overflow-hidden rounded-t-lg pb-1.5 text-xs text-foreground",
          onClose ? "ps-3 pe-2" : "px-3",
          className
        )}
      >
        {children}
        {onClose ? (
          <button
            type="button"
            className="flex size-4 shrink-0 items-center justify-center rounded-md hover:bg-foreground/10"
            onClick={onClose}
            title={closeLabel}
            aria-label={closeLabel}
          >
            <X className="size-3" aria-hidden />
          </button>
        ) : null}
      </div>
    </div>
  )
}
