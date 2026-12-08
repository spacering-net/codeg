"use client"

/**
 * Extension views of the sidebar (plan §8.5 `sidebarViews`, phase two): an
 * extra entry in the sidebar's view switch whose content is one of the
 * extension's panels.
 *
 * Owner after K2: B4. K2 put `<ExtensionSidebarViewItems>` first in the
 * sidebar's view options menu and wrapped the list body: while
 * `useActiveExtensionSidebarView()` names a view, `<ExtensionSidebarView>`
 * replaces the conversation list.
 */

import type { PanelKey } from "@/lib/extensions/types.gen"
import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

/** The sidebar view an extension contributes that is showing, if any. */
export function useActiveExtensionSidebarView(): PanelKey | null {
  // NOT_IMPLEMENTED(B4)
  return null
}

/** The view switch's entries ("Conversations" and the extensions' views). */
export function ExtensionSidebarViewItems() {
  const enabled = useExtensionUiEnabled()
  if (!enabled) return null
  // NOT_IMPLEMENTED(B4)
  return null
}

export interface ExtensionSidebarViewProps {
  /** The panel the view shows. */
  panelKey: PanelKey
}

/** An extension view as the sidebar's content. */
export function ExtensionSidebarView(props: ExtensionSidebarViewProps) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B4)
  return <span hidden data-ext-stub="B4" />
}
