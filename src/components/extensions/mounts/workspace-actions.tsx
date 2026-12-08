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
