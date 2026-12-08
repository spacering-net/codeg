"use client"

/**
 * Extension buttons in the workspace header (plan §8.5 `workspaceActions`,
 * phase two). The command or panel gets the folder id. On narrow screens
 * (and in the mobile title bar) they collapse into a menu.
 *
 * Owner after K2: B3. K2 put `<ExtensionWorkspaceActions>` first in the
 * desktop right edge chrome's button cluster and `compact` first in the
 * mobile folder title bar's right cluster.
 */

import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionWorkspaceActionsProps {
  /** Everything in one menu button (mobile, narrow). */
  compact?: boolean
}

/**
 * How wide (px at 100% zoom) the extensions' buttons make the desktop right
 * edge cluster: `rightChromeClusterWidth` and every `rightChromeReserve`
 * caller add it, so tabs never run under the buttons. 0 while extensions are
 * off or nothing is shown.
 */
export function useExtensionWorkspaceActionsWidth(): number {
  // NOT_IMPLEMENTED(B3)
  return 0
}

/** The extensions' workspace header buttons for the current folder. */
export function ExtensionWorkspaceActions(
  props: ExtensionWorkspaceActionsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B3)
  return <span hidden data-ext-stub="B3" />
}
