"use client"

/**
 * Harness › Extensions (plan §10.4, prototype ①②): installed extensions and
 * development links grouped by channel, each row with its source label,
 * version, status, update hint and actions (enable/disable, settings, logs,
 * restart, check for updates, update, replace source, uninstall); the
 * detail pane; the "Install extension" menu (from a source, load a local
 * folder, extension sources). U1 replaces this file. The integrator
 * registers it as the `extensions` section (`HARNESS_SECTION_IDS`,
 * `SECTION_VIEWS`, the refresh switch) shown only while the switch is on.
 * Section views take no props.
 */

import { useExtensionsEnabled } from "@/lib/extensions/experimental"

export function ExtensionsSection() {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U1)
  return <div data-ext-stub="U1" className="h-full min-h-0" />
}
