"use client"

/**
 * The window context an extension panel sends with its requests
 * (`PanelContext`): the workspace folder and the conversation this window
 * shows, as strings. The folder is the active one (driven by the active
 * tab, `useActiveFolder`); the conversation is the active tab's, when that
 * tab is a saved conversation.
 */

import { useMemo } from "react"

import { useActiveFolder } from "@/contexts/active-folder-context"
import type { PanelContext } from "@/lib/extensions/types.gen"
import { useTabStore } from "@/stores/tab-store"

export function useExtensionPanelContext(): PanelContext {
  const { activeFolderId } = useActiveFolder()
  const conversationId = useTabStore(
    (state) =>
      state.tabs.find((tab) => tab.id === state.activeTabId)?.conversationId ??
      null
  )
  return useMemo(
    () => ({
      folderId: activeFolderId != null ? String(activeFolderId) : null,
      conversationId: conversationId != null ? String(conversationId) : null,
    }),
    [activeFolderId, conversationId]
  )
}
