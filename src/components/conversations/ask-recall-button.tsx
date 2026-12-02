"use client"

import { MessageCircle } from "lucide-react"
import { useTranslations } from "next-intl"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useTabStore } from "@/contexts/tab-context"
import { useAskConversations } from "@/hooks/use-ask-conversations"
import { useAskConversationDrawerStore } from "@/stores/ask-conversation-drawer-store"
import type { AgentType } from "@/lib/types"

export function AskRecallButton({
  conversationId,
}: {
  conversationId: number | null
}) {
  const t = useTranslations("Folder.askConversations")
  const asks = useAskConversations(conversationId)
  const { isOpen, activeTab, openTab, setOpen } = useAuxPanelContext()
  if (conversationId == null || !asks?.length) return null
  return (
    <button
      type="button"
      className="inline-flex h-7 shrink-0 items-center gap-1 rounded px-1.5 text-xs text-muted-foreground hover:bg-muted"
      aria-label={t("recall", { count: asks.length })}
      title={t("recall", { count: asks.length })}
      onClick={() => {
        const tabs = useTabStore.getState()
        const parent = tabs.tabs.find(
          (tab) => tab.conversationId === conversationId
        )
        if (isOpen && activeTab === "ask" && parent?.id === tabs.activeTabId) {
          setOpen(false)
          return
        }
        if (parent) tabs.switchTab(parent.id)
        const state = useAskConversationDrawerStore.getState()
        const remembered = state.activeByParent[conversationId]
        if (remembered) {
          state.followParent(conversationId)
          openTab("ask")
        } else {
          const row = asks[0]
          state.openExisting({
            kind: "ask",
            parentConversationId: conversationId,
            conversationId: row.id,
            folderId: row.folder_id,
            agentType: row.agent_type as AgentType,
            workingDir: parent?.workingDir ?? null,
          })
          openTab("ask")
        }
      }}
    >
      <MessageCircle className="size-3.5" />
      {asks.length}
      {asks.some((row) => row.status === "in_progress") && (
        <span className="size-1.5 rounded-full bg-primary motion-safe:animate-pulse" />
      )}
    </button>
  )
}
