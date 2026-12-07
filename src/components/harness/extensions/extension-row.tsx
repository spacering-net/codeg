"use client"

/**
 * One row of the extensions list (prototype ①②): icon, title, version,
 * source label ("from npm · not reviewed"), the one status
 * (`ExtensionStatus`), the runtime, high-impact marks, an update hint, and
 * the row's actions. U1 replaces this file. Export name and props are final.
 */

import type { ExtensionListItem } from "@/lib/extensions/types.gen"

export interface ExtensionRowProps {
  item: ExtensionListItem
  /** The row is the one the detail pane shows. */
  selected: boolean
  onSelect: () => void
}

export function ExtensionRow({ item }: ExtensionRowProps) {
  // NOT_IMPLEMENTED(U1)
  return <li data-ext-stub="U1" data-instance={item.instance} />
}
