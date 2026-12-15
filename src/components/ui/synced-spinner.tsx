"use client"

/**
 * A spinner on the screen's shared phase (10.8): every one of them points
 * the same way. Under reduced motion it pulses instead (globals.css).
 */

import { Loader2 } from "lucide-react"

import {
  SPIN_MS,
  SPIN_SMALL_MS,
  useSyncedSpinRef,
} from "@/lib/motion/synced-spin"
import { cn } from "@/lib/utils"

// A size utility of its own (`size-3.5`, `sm:h-4`), not `max-w-*` / `min-h-*`
// or one aimed at a descendant (`[&_svg]:size-4`).
const EXPLICIT_SIZE_RE = /(?:^|\s)(?:[\w-]+:)*(?:size|w|h)-/

export function SyncedSpinner({
  small,
  className,
}: {
  /** The quicker one (700ms a turn) for small, short waits. */
  small?: boolean
  className?: string
}) {
  const spinRef = useSyncedSpinRef(small ? SPIN_SMALL_MS : SPIN_MS)
  const hasExplicitSize = Boolean(className && EXPLICIT_SIZE_RE.test(className))
  return (
    /* The rotation runs on an HTML span, not the SVG: Chromium falls back from
       compositor rotation to main-thread style recalc on `<svg>` elements. */
    <span
      ref={spinRef}
      aria-hidden
      data-slot="synced-spinner"
      className={cn(
        "flex w-fit shrink-0 items-center justify-center",
        small ? "motion-spin-small" : "motion-spin",
        className
      )}
    >
      <Loader2
        aria-hidden
        className={hasExplicitSize ? "size-full" : undefined}
      />
    </span>
  )
}
