"use client"

/**
 * The consent dialog for a staged preview (prototype ④⑤): grants, the
 * high-impact abilities ("runs code", "can answer permissions", "can rewrite
 * prompts", "adds agent tools"), the source label, the fingerprint; for an
 * update or a source replacement the grant changes. Install / agree confirms
 * (`extensions_confirm_install` with `preview.consentSha256`); cancel
 * discards (`extensions_discard_preview`); a drifted selector offers
 * "preview again". U1 replaces this file. Export name and props are final.
 */

import type {
  InstallConfirmResponse,
  InstallPreviewResponse,
} from "@/lib/extensions/types.gen"

export interface InstallPreviewDialogProps {
  staged: InstallPreviewResponse
  /** Closed: installed, cancelled (preview discarded) or failed. */
  onClose: () => void
  onInstalled?: (installed: InstallConfirmResponse) => void
}

export function InstallPreviewDialog({ staged }: InstallPreviewDialogProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-preview-id={staged.previewId} />
}
