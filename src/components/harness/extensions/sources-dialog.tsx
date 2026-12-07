"use client"

/**
 * "Extension sources" (prototype ⑧, plan §10.4): indexes (add, remove,
 * refresh, last fetch, "not encrypted" for http), the npm registry and its
 * token (never shown back), GitHub hosts and their account status with a
 * link to the forge settings. U1 replaces this file. Export name and props
 * are final.
 */

export interface ExtensionSourcesDialogProps {
  onClose: () => void
}

export function ExtensionSourcesDialog({
  onClose,
}: ExtensionSourcesDialogProps) {
  void onClose
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" />
}
