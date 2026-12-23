import { updateConversationStatus } from "@/lib/api"
import type { ConversationStatus } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/**
 * Mark a conversation completed, or open it again (the sidebar row's button
 * does the same): shown at once, and put right by a fetch if the backend
 * refused.
 */
export function setConversationCompleted(id: number, completed: boolean): void {
  const { updateConversationLocal, refreshConversations } =
    useAppWorkspaceStore.getState()
  const status: ConversationStatus = completed ? "completed" : "in_progress"
  updateConversationLocal(id, { status })
  updateConversationStatus(id, status).catch((err) => {
    console.error("[MobileConversation] status:", err)
    void refreshConversations()
  })
}
