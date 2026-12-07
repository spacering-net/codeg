"use client"

/**
 * An extension's detail pane (prototype ①): source card, integrity check,
 * consented grants with high-impact marks, contributions, settings summary,
 * data size, and the actions. Reads `extensions_get`. U1 replaces this file.
 * Export name and props are final.
 */

import type { InstanceId } from "@/lib/extensions/types.gen"

export interface ExtensionDetailPaneProps {
  instance: InstanceId
  /** Back to the list (narrow layouts). */
  onClose: () => void
}

export function ExtensionDetailPane({ instance }: ExtensionDetailPaneProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-instance={instance} />
}
