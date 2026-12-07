"use client"

/**
 * The extension events that act on the window: `extensions://open-panel`
 * (`ui/openPanel`: open the aux tab or the page) and `extensions://notify`
 * (`notify/toast` as a toast; `notify/system` from a server backend as a
 * system notification on a desktop client, a toast in a browser — plan
 * deltas D61).
 * Mounted once per window next to `ExtensionsSync`. U3 replaces this file.
 * Export name is final; no props.
 */

import { useExtensionsEnabled } from "@/lib/extensions/experimental"

export function ExtensionUiEvents(): null {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U3): subscribe with onOpenPanel / onExtensionNotification.
  return null
}
