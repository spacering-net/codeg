"use client"

/**
 * Extension attachment sources in the composer's "+" menu (plan §8.5
 * `attachmentSources`, phase two): a searchable source (debounced
 * `attachmentSearch`), a result list, and on choosing an item its text
 * snapshot (`attachmentResolve`) attached to the prompt.
 *
 * Owner after K2: B1. K2 passes `<ExtensionAttachmentSourceItems>` to
 * `ComposerAddMenu` as its `extensionItems` from `message-input.tsx`; B1
 * wires `onAttach` into the composer's attachments.
 */

import type { AttachmentResolveResult } from "@/lib/extensions/types.gen"
import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionAttachmentSourceItemsProps {
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** Attaches a resolved item's text snapshot. */
  onAttach?: (attachment: AttachmentResolveResult) => void
}

/** The menu items of the extensions' attachment sources. */
export function ExtensionAttachmentSourceItems(
  props: ExtensionAttachmentSourceItemsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B1)
  return <span hidden data-ext-stub="B1" />
}
