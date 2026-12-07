"use client"

/**
 * "Uninstall <title>?" (prototype ⑤): what goes with it (files, data of the
 * given size, settings and setting secrets), then `extensions_uninstall`.
 * U1 replaces this file. Export name and props are final.
 */

import type { ExtensionListItem } from "@/lib/extensions/types.gen"

export interface UninstallExtensionDialogProps {
  item: ExtensionListItem
  /** The data directory's size, when the detail read it. */
  dataBytes?: number | null
  onClose: () => void
}

export function UninstallExtensionDialog({
  item,
}: UninstallExtensionDialogProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-instance={item.instance} />
}
