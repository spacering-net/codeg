"use client"

/**
 * Extension badges at the end of the sidebar's workspace rows (plan §8.5
 * `workspaceBadges`, phase two): the host asks each extension for the
 * visible rows in one debounced batch (`contrib/request` `workspaceBadges`)
 * and shows short text with a tone.
 *
 * Owner after K2: B4. K2 put `<ExtensionWorkspaceBadge folderId>` in
 * `FolderHeader` (`sidebar-conversation-list.tsx`) before the live-activity
 * badge; B4 adds the batching (a provider over the visible rows).
 */

import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionWorkspaceBadgeProps {
  /** The row's folder. */
  folderId: number
}

/** The extensions' badges of one workspace row. */
export function ExtensionWorkspaceBadge(props: ExtensionWorkspaceBadgeProps) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B4)
  return null
}
