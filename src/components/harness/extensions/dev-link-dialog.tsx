"use client"

/**
 * "Load a local folder (development)" (prototype ⑨, plan §9.3): a path on
 * the backend's machine (the native picker only on a local desktop), trust
 * and load (`extensions_dev_link`; `consentRequired` shows the preview and
 * calls again with its consent), and the "permissions changed" confirmation
 * after a hot reload. U1 replaces this file. Export name and props are
 * final.
 */

import type { ExtensionId } from "@/lib/extensions/types.gen"

export interface DevLinkDialogProps {
  /** Re-confirm an existing link whose grants changed. */
  relink?: { id: ExtensionId; path: string } | null
  onClose: () => void
}

export function DevLinkDialog({ relink }: DevLinkDialogProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-relink={relink ? relink.id : undefined} />
}
