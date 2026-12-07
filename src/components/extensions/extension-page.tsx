"use client"

/**
 * The `extension` workbench route (plan §8.2 "全页", deltas D44): the page
 * shows `<ExtensionPanelHost placement="page">` for the store's
 * `pageTarget`; the title strip shows the panel title and, in small grey
 * text after it, the extension name (left out when the two are equal). U3
 * replaces this file and registers both in `WORKBENCH_ROUTES` /
 * `WORKBENCH_ROUTE_STRIPS`. Export names are final; both take no props.
 */

import { useExtensionsEnabled } from "@/lib/extensions/experimental"

export function ExtensionPage() {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U3): the page for `pageTarget`.
  return <div data-ext-stub="U3" className="h-full min-h-0" />
}

export function ExtensionPageTitle() {
  const enabled = useExtensionsEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(U3): <WorkbenchPageTitle title trail />.
  return <span data-ext-stub="U3" hidden />
}
