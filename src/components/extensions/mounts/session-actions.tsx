"use client"

/**
 * Extension actions on a conversation (plan §8.5 `sessionActions`, phase
 * two): buttons in its header, items in its context menu (and the header's
 * "more" menu). The command or panel gets the conversation id.
 *
 * Owner after K2: B3. K2 put `<ExtensionSessionHeaderActions>` in
 * `conversation-detail-header.tsx` (before the "more" menu),
 * `<ExtensionSessionMenuItems variant="dropdown">` at the end of that menu,
 * and `<ExtensionSessionMenuItems variant="context">` in the sidebar
 * conversation card's context menu.
 */

import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionSessionActionsProps {
  /** The conversation; `null` for a draft that has none yet (nothing shown). */
  conversationId: number | null
  /** Its workspace folder. */
  folderId: number | null
}

/** The extensions' buttons in a conversation's header. */
export function ExtensionSessionHeaderActions(
  props: ExtensionSessionActionsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B3)
  return <span hidden data-ext-stub="B3" />
}

export interface ExtensionSessionMenuItemsProps extends ExtensionSessionActionsProps {
  /** Which menu the items go into: the header's dropdown or a context menu
   *  (the two use different item components). */
  variant: "dropdown" | "context"
}

/** The extensions' items in a conversation's menus. */
export function ExtensionSessionMenuItems(
  props: ExtensionSessionMenuItemsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B3)
  return null
}
