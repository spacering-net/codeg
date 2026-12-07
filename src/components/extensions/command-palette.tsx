"use client"

/**
 * The minimal command palette (plan §8.2, `Mod+Shift+P`). U3 replaces this
 * file: lists extension commands first (title in the current language, the
 * extension name as a keyword, the keybinding at the row's end), runs one
 * with `invokeCommand` and reports a `CallOutcome` error as a toast; Codeg's
 * own commands join later. The host owns the open state and the shortcut and
 * is mounted once per window next to the other global listeners (plan
 * deltas D53). Export names and props are final.
 */

import { useExtensionsEnabled } from "@/lib/extensions/experimental"

export interface CommandPaletteProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

export function CommandPalette({ open }: CommandPaletteProps) {
  const enabled = useExtensionsEnabled()
  if (!enabled || !open) return null
  // NOT_IMPLEMENTED(U3): the cmdk dialog.
  return <span data-ext-stub="U3" hidden />
}

/** Owns the palette's open state and its shortcut; renders the palette. */
export function CommandPaletteHost() {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U3): Mod+Shift+P, then <CommandPalette />.
  return <span data-ext-stub="U3" hidden />
}
