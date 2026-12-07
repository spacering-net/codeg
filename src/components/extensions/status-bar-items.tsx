"use client"

/**
 * The extensions' status bar items (plan §8.2 "状态栏", deltas D53): on the
 * right, left of the built-in right-side items; at most 3 per extension;
 * text, icon, tone and tooltip (native `title`, as text only); a click runs
 * the item's command. Follows the built-in items' mobile rules. U3 replaces
 * this file and mounts it in `status-bar.tsx`. Export name and props are
 * final.
 */

import { useExtensionsEnabled } from "@/lib/extensions/experimental"

export interface StatusBarExtensionsProps {
  /** The mobile status bar. */
  compact?: boolean
}

export function StatusBarExtensions({ compact }: StatusBarExtensionsProps) {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U3)
  return (
    <span data-ext-stub="U3" data-compact={compact ? "" : undefined} hidden />
  )
}
