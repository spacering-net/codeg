import { useCallback } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { useTabActions } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useLatestCall } from "@/hooks/use-latest-call"
import { getFolderConversation } from "@/lib/api"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import type { DbConversationSummary } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useAskConversationDrawerStore } from "@/stores/ask-conversation-drawer-store"
import { useConversationJumpStore } from "@/stores/conversation-jump-store"

/**
 * Opens the conversation a search found, at the message that has the words (as
 * it opens otherwise when only its title has them).
 *
 * An ask conversation opens where it does from its main conversation: in the
 * drawer beside it. When the main one can't be read, it gets a tab of its own,
 * as from the sidebar.
 */
export function useOpenSearchHit(): (hit: ConversationSearchHit) => void {
  const { openTab } = useTabActions()
  const { openConversations } = useWorkbenchRoute()
  const request = useConversationJumpStore((state) => state.request)
  const beginOpen = useLatestCall()
  const t = useTranslations("Folder.askConversations")
  return useCallback(
    ({ conversation, best }: ConversationSearchHit) => {
      const latest = beginOpen()

      const open = (row: DbConversationSummary) => {
        // Leave any workbench route (e.g. Automations), or the conversation
        // stays behind it: opening the tab already in front changes nothing.
        openConversations()
        openTab(row.folder_id, row.id, row.agent_type, true)
      }
      const jump = () => {
        if (best) request(conversation.id, { matchId: best.match_id })
      }
      const openInTab = () => {
        // Before it opens, so the view finds it as it mounts.
        jump()
        open(conversation)
      }
      const openBeside = (main: DbConversationSummary) => {
        const { allFolders } = useAppWorkspaceStore.getState()
        const shown = useAskConversationDrawerStore.getState().openExisting({
          kind: "ask",
          parentConversationId: main.id,
          conversationId: conversation.id,
          agentType: conversation.agent_type,
          folderId: conversation.folder_id,
          workingDir:
            allFolders.find((folder) => folder.id === conversation.folder_id)
              ?.path ?? null,
        })
        // The drawer holds a question that hasn't gone out: nothing moves.
        if (!shown) {
          toast.warning(t("pendingFirstMessage"))
          return
        }
        jump()
        open(main)
      }

      const mainId = conversation.parent_id
      if (conversation.kind !== "ask" || mainId == null) {
        openInTab()
        return
      }
      const main = useAppWorkspaceStore
        .getState()
        .conversations.find((row) => row.id === mainId)
      if (main) {
        openBeside(main)
        return
      }
      // Not in the workspace's list (a sub-agent's own conversation isn't).
      // Only the summary is read; one turn is the smallest window there is.
      getFolderConversation(mainId, { tailTurns: 1 }).then(
        ({ summary }) => {
          if (latest()) openBeside(summary)
        },
        () => {
          if (latest()) openInTab()
        }
      )
    },
    [beginOpen, openTab, openConversations, request, t]
  )
}
