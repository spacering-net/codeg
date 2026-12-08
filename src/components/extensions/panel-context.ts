"use client"

/**
 * The window context an extension panel sends with its requests
 * (`PanelContext`): the workspace folder and the conversation this window
 * shows, as strings. The folder is the active one (driven by the active
 * tab, `useActiveFolder`); the conversation is the active tab's, when that
 * tab is a saved conversation. A draft tab without a folder (its folder id
 * is the `0` placeholder) has no folder here.
 */

import { useMemo } from "react"

import { useActiveFolder } from "@/contexts/active-folder-context"
import type { PanelContext } from "@/lib/extensions/types.gen"
import { useTabStore } from "@/stores/tab-store"

/** An id as the context carries it: only a real (positive) one. A draft
 *  tab without a folder marks it with `0`, which is no folder. */
function contextId(id: number | null | undefined): string | null {
  return id != null && Number.isFinite(id) && id > 0 ? String(id) : null
}

/** The context for an active folder and conversation id. */
export function panelContextOf(
  activeFolderId: number | null | undefined,
  conversationId: number | null | undefined
): PanelContext {
  return {
    folderId: contextId(activeFolderId),
    conversationId: contextId(conversationId),
  }
}

export function useExtensionPanelContext(): PanelContext {
  const { activeFolderId } = useActiveFolder()
  const conversationId = useTabStore(
    (state) =>
      state.tabs.find((tab) => tab.id === state.activeTabId)?.conversationId ??
      null
  )
  return useMemo(
    () => panelContextOf(activeFolderId, conversationId),
    [activeFolderId, conversationId]
  )
}
