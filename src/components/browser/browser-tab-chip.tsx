"use client"

/**
 * One tab, drawn once.
 *
 * The workspace's own bar (`file-workspace-tab-bar.tsx`) and the page strip
 * above the assistant panel's browser show the same thing — a glyph, a title
 * that fades instead of ellipsizing, and a ✕ that only owns space when the tab
 * is lit — so they render the same element rather than two lookalikes that
 * drift apart. A caller supplies the record (its icon, its name, its handlers);
 * the shape, the classes, and the browser `::before` hairline / reverse-corner
 * seat (globals.css) live here.
 *
 * The wrapper is the caller's: the workspace bar needs it to be a `Reorder.Item`
 * (drag) and the panel needs it to be a plain flex child, but both must carry
 * `BROWSER_TAB_ITEM` so the strip's flex maths — equal `basis-48`, shrink
 * together — is identical.
 */

import { memo, type MouseEvent, type ReactNode } from "react"
import { X } from "lucide-react"

import { cn } from "@/lib/utils"

/** The flex child of a browser-style strip: equal width, shrinks with its peers. */
export const BROWSER_TAB_ITEM =
  "browser-tab-item min-w-0 grow-0 shrink basis-48 data-[active=true]:z-10"

/** The row those children sit in (flush, no gutter — the hairline divides). */
export const BROWSER_TAB_ROW =
  "flex h-full min-w-0 flex-1 items-stretch gap-0 overflow-hidden pt-1.5 pl-2"

/** The concave feet under the lit tab; decorative, never laid out. */
export function BrowserTabSeat() {
  return <span aria-hidden className="browser-tab-seat" />
}

interface BrowserTabChipProps {
  /** The leading glyph (`FileTabIcon` in the bar, a globe in the panel). */
  icon: ReactNode
  title: string
  /** Hover text: title, then the address on a second line. */
  hint?: string
  active: boolean
  /** Unsaved marker for file tabs (`*`); browser tabs never set it. */
  dirty?: boolean
  /** Restored-but-not-loaded, drawn faded the way browsers discard a tab. */
  muted?: boolean
  closeLabel: string
  /** Marks the element in the DOM (`data-browser-chip`) for tests and CDP. */
  chipId?: string
  onSelect: () => void
  onClose: () => void
  /** Middle click closes, as it does in every browser. */
  onAuxClick?: (event: MouseEvent) => void
  /** Browser-style tab (default) vs. the standalone rounded pill. */
  embedded?: boolean
}

export const BrowserTabChip = memo(function BrowserTabChip({
  icon,
  title,
  hint,
  active,
  dirty,
  muted,
  closeLabel,
  chipId,
  onSelect,
  onClose,
  onAuxClick,
  embedded = true,
}: BrowserTabChipProps) {
  return (
    <div
      role="tab"
      aria-selected={active}
      data-browser-chip={chipId}
      onClick={onSelect}
      onMouseDown={onAuxClick}
      className={cn(
        "group/filetab relative flex h-full items-center gap-1.5 text-xs",
        "cursor-pointer select-none transition-colors",
        embedded
          ? [
              // White (bg-background) active fill, rounded top, reaching the
              // strip's bottom so it merges into the header below. With a
              // workspace background image on, the whole strip + all tabs go
              // transparent; a hairline bottom border (ws-strip-line) runs under
              // every non-active region while the active tab is outlined by the
              // browser-tab-item "archway" instead. `overflow-hidden` clips the
              // shrunken row; `pb-1.5` balances the group's `pt-1.5` so content
              // centers on the strip midline, not 3px low.
              "browser-tab-content w-full min-w-0 overflow-hidden rounded-t-lg px-2 pb-1.5",
              active
                ? "bg-background ws-transparent-bg text-foreground"
                : "isolate browser-tab-hover text-muted-foreground hover:text-foreground ws-strip-line",
            ]
          : [
              "shrink-0 rounded-full px-3 hover:bg-primary/8",
              active
                ? "bg-primary/10 text-foreground"
                : "text-muted-foreground",
            ]
      )}
      title={hint ?? title}
    >
      {icon}
      <span
        className={cn(
          // Instead of an ellipsis the overflowing title fades out on the right,
          // dissolving toward the ✕ so the full width is used.
          embedded
            ? "min-w-0 flex-1 overflow-hidden whitespace-nowrap browser-tab-label"
            : "truncate max-w-[11.25rem]",
          muted && "opacity-60"
        )}
      >
        {title}
        {dirty ? " *" : ""}
      </span>
      <button
        type="button"
        data-browser-chip-close={chipId}
        className={cn(
          // Round, like the strip's own "+".
          "rounded-full hover:bg-foreground/10",
          // Embedded: an absolute overlay pinned to the right edge, so it claims
          // no row space — the label runs underneath and fades (browser-tab-label).
          // Centered via top-0 bottom-1.5 my-auto (no transform → crisp on WebKit).
          embedded
            ? "absolute right-2 top-0 bottom-1.5 my-auto flex h-4 w-4 items-center justify-center"
            : "shrink-0 p-0.5",
          active
            ? "opacity-100"
            : embedded
              ? "opacity-0 pointer-events-none group-hover/filetab:opacity-100 group-hover/filetab:pointer-events-auto"
              : "opacity-0 group-hover/filetab:opacity-100"
        )}
        onClick={(event) => {
          event.stopPropagation()
          onClose()
        }}
        aria-label={closeLabel}
        title={closeLabel}
      >
        <X className="h-3 w-3" />
      </button>
    </div>
  )
})
