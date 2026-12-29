"use client"

import { useCallback, useEffect, useState } from "react"
import { useOptionalWorkspaceView } from "@/contexts/workspace-context"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { isImeCompositionKey } from "@/lib/ime-composition"
import {
  isShortcutRecorderArmed,
  matchShortcutEvent,
} from "@/lib/keyboard-shortcuts"
import { tabShortcutTarget, workspacePaneOf } from "@/lib/menu-close-shortcut"

/** What finds in itself or takes every key, and what lies over the
 *  conversation: the shortcut pressed in there is not for it. */
const NOT_THE_CONVERSATION = [
  '[data-terminal-panel-region="true"]',
  ".xterm",
  ".monaco-editor",
  "[data-browser-tab-view]",
  '[role="dialog"]',
  '[role="alertdialog"]',
  '[role="menu"]',
].join(", ")

/**
 * Whether the search in one conversation is open: from the
 * `find_in_conversation` shortcut, which goes to the `active` conversation
 * alone, until it is closed or the conversation leaves the screen (`shown`).
 */
export function useConversationFind({
  active,
  shown,
}: {
  active: boolean
  shown: boolean
}): {
  /** How often it was asked for since it was closed; 0 while it is. */
  asked: number
  close: () => void
} {
  const { shortcuts } = useShortcutSettings()
  const shortcut = shortcuts.find_in_conversation
  // Of the two panes, the keys are for the one used last, as for their tabs.
  const view = useOptionalWorkspaceView()
  const conversationInUse =
    view === null ||
    tabShortcutTarget(
      view.mode,
      view.activePane,
      view.filesMaximized,
      view.conversationMaximized
    ).conversation

  const [asked, setAsked] = useState(0)
  if (!shown && asked !== 0) setAsked(0)
  const close = useCallback(() => setAsked(0), [])

  const listens = active && shown
  useEffect(() => {
    if (!listens) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || isShortcutRecorderArmed()) return
      if (isImeCompositionKey(event)) return
      if (!matchShortcutEvent(event, shortcut)) return
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest(NOT_THE_CONVERSATION)) return
      // Where the focus is says more than the pane that was used last: a file
      // opened from the conversation leaves the focus in its composer.
      const pane = target && workspacePaneOf(target)
      if (pane ? pane !== "conversation" : !conversationInUse) return
      event.preventDefault()
      setAsked((times) => times + 1)
    }
    document.addEventListener("keydown", onKeyDown)
    return () => document.removeEventListener("keydown", onKeyDown)
  }, [listens, shortcut, conversationInUse])

  return { asked, close }
}
