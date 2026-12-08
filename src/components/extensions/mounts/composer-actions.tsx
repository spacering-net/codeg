"use client"

/**
 * Extension buttons next to the message input (plan §8.5
 * `composerActions`, phase two): insert text, a one-level menu, run a
 * command, open a panel.
 *
 * Owner after K2: B1. K2 put `<ExtensionComposerActions>` after the session
 * settings picker in `message-input.tsx`'s toolbar.
 */

import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionComposerActionsProps {
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** Whether the input is disabled. */
  disabled: boolean
  /** Inserts text at the caret (an action's `insertText`). B1 wires it. */
  onInsertText?: (text: string) => void
}

/** The extensions' composer buttons. */
export function ExtensionComposerActions(props: ExtensionComposerActionsProps) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B1)
  return <span hidden data-ext-stub="B1" />
}
