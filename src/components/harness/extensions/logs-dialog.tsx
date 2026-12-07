"use client"

/**
 * An extension's logs (prototype ⑦): all / warnings / errors (filtered
 * here), follow (`extensions_logs` with `waitMs` in a loop, stopped when the
 * dialog closes), restart, copy. U1 replaces this file. Export name and
 * props are final.
 */

import type { InstanceId } from "@/lib/extensions/types.gen"

export interface ExtensionLogsDialogProps {
  instance: InstanceId
  onClose: () => void
}

export function ExtensionLogsDialog({ instance }: ExtensionLogsDialogProps) {
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" data-instance={instance} />
}
