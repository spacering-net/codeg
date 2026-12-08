"use client"

/**
 * Extension items in a conversation's timeline (plan §8.5 `timelineItems`,
 * phase two): the items extensions appended
 * (`conversations/appendTimelineItem`), read with `listTimelineItems` and
 * refreshed on `extensions://timeline-changed`, each drawn by its kind's
 * renderer (a json-render spec with the item's data as state, or a frame
 * panel).
 *
 * Owner after K2: B2 (with its wiring in `message-list-view.tsx`).
 */

import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionTimelineItemsProps {
  /** The conversation. */
  conversationId: number
}

/** A conversation's extension timeline items. */
export function ExtensionTimelineItems(props: ExtensionTimelineItemsProps) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B2)
  return <span hidden data-ext-stub="B2" />
}
