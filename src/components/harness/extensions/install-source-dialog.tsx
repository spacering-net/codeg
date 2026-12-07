"use client"

/**
 * "Install from a source" (prototype ③): one input that recognizes npm
 * names, GitHub addresses, local paths and archive URLs as the user types
 * (`extensions_parse_source`, debounced, offline), then previews
 * (`extensions_preview_install`) and hands the staged preview on. U1
 * replaces this file. Export name and props are final.
 */

import type { InstallPreviewResponse } from "@/lib/extensions/types.gen"

export interface InstallFromSourceDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** A preview is staged: show the consent dialog for it. */
  onPreviewed: (staged: InstallPreviewResponse) => void
}

export function InstallFromSourceDialog({
  open,
}: InstallFromSourceDialogProps) {
  if (!open) return null
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" />
}
