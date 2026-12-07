"use client"

/**
 * An extension's settings dialog (prototype ⑥): `<ExtensionSettingsForm>`
 * plus, for an extension granted `hooks:permission` or
 * `permissions:respond`, the "answer permissions automatically" switch
 * (`extensions_set_auto_answer_permissions`, on by default). U1 replaces
 * this file. Export name and props are final.
 */

import type { ExtensionListItem } from "@/lib/extensions/types.gen"

export interface ExtensionSettingsDialogProps {
  item: ExtensionListItem
  onClose: () => void
}

export function ExtensionSettingsDialog({
  item,
}: ExtensionSettingsDialogProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-instance={item.instance} />
}
