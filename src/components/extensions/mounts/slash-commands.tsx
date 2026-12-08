"use client"

/**
 * Extension slash commands in the message input's `/` menu (plan §8.5
 * `slashCommands`, phase two). Handled in Codeg, never sent to the agent:
 * choosing one asks the extension (`contrib/request` `slashCommand`) and
 * applies its `SlashCommandResult` to the draft (insert, replace, clear), or
 * runs a command / opens a panel.
 *
 * Owner after K2: B1. K2 put `<ExtensionSlashCommandRows>` at the end of the
 * `/` menu in `message-input.tsx`; B1 also makes the menu's visibility and
 * keyboard selection count these rows.
 */

import type { SlashCommandResult } from "@/lib/extensions/types.gen"
import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionSlashCommandRowsProps {
  /** What follows `/` in the draft so far. */
  filter: string
  /** The input's conversation, when it exists. */
  conversationId: number | null
  /** The workspace folder's path, when the input has one. */
  folderPath: string | null
  /** The whole draft (sent as `draft`). B1 passes it. */
  draft?: string
  /** Applies a chosen command's validated result to the draft. B1 wires
   *  it. */
  onResult?: (result: SlashCommandResult) => void
}

/** The extension rows of the `/` menu; nothing while extensions are off. */
export function ExtensionSlashCommandRows(
  props: ExtensionSlashCommandRowsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B1)
  return <span hidden data-ext-stub="B1" />
}
