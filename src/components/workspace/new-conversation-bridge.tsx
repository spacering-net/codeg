"use client"

import { useEffect, useRef } from "react"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore, windowPlaceOf } from "@/stores/tab-store"
import { useTabActions } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import {
  listenNewConversation,
  takeNewConversationFromAddress,
} from "@/lib/new-conversation-open"
import type { AgentType } from "@/lib/types"

/**
 * Starts a conversation with the agent another window asked for
 * (`openNewConversation`), or the workspace was opened for
 * (`?newConversation=`): in the folder that is open, else without one. One
 * asked for before the tabs are back waits for them.
 */
export function NewConversationBridge() {
  const foldersHydrated = useAppWorkspaceStore((s) => s.foldersHydrated)
  const tabsHydrated = useTabStore((s) => s.tabsHydrated)
  const ready = foldersHydrated && tabsHydrated
  const { openNewConversationTab, openChatModeTab } = useTabActions()
  const { openConversations } = useWorkbenchRoute()

  const waiting = useRef<AgentType | null>(null)
  const startRef = useRef(() => {})
  useEffect(() => {
    const start = () => {
      const forceAgent = waiting.current
      if (!ready || !forceAgent) return
      waiting.current = null
      openConversations()
      const { folderId } = windowPlaceOf(useTabStore.getState())
      const folder =
        folderId == null
          ? undefined
          : useAppWorkspaceStore.getState().getFolder(folderId)
      if (folder) {
        openNewConversationTab(folder.id, folder.path, { forceAgent })
      } else {
        openChatModeTab({ forceAgent })
      }
    }
    startRef.current = start
    // Once the tab provider has settled which tab is active: its own effects
    // of this moment run after this one.
    queueMicrotask(start)
  }, [ready, openConversations, openNewConversationTab, openChatModeTab])

  useEffect(() => {
    const ask = (agentType: AgentType) => {
      waiting.current = agentType
      startRef.current()
    }
    const asked = takeNewConversationFromAddress()
    if (asked) waiting.current = asked
    return listenNewConversation(ask)
  }, [])

  return null
}
