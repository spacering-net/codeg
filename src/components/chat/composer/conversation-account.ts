import { instanceOf } from "@/components/agents/instance-picker"
import { draftAccountOf } from "@/components/chat/composer/composer-account"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useDraftAccountsStore } from "@/stores/draft-accounts-store"
import type { TabItem } from "@/stores/tab-store"

/**
 * The account a tab's conversation runs on, or its draft is set to, as known
 * now: what the live session says (newer after a move), else the row, else the
 * pick the row was just created from. `null` while nothing says it: never the
 * default account on a guess.
 */
export function accountOfTab(
  tab: Pick<
    TabItem,
    "id" | "agentType" | "folderId" | "conversationId" | "runtimeConversationId"
  >
): AgentInstanceId | null {
  const { conversations, allFolders } = useAppWorkspaceStore.getState()
  const pick = useDraftAccountsStore.getState().picks[tab.id]
  if (tab.conversationId === null) {
    const folder = allFolders.find((f) => f.id === tab.folderId)
    return draftAccountOf(tab.agentType, pick, folder?.default_agent_instance)
  }
  const runtime = useConversationRuntimeStore.getState()
  const runtimeId = tab.runtimeConversationId ?? tab.conversationId
  const said = selectSessionView(runtime, runtimeId)?.instance
  if (said) return instanceOf(tab.agentType, said)
  const row =
    conversations.find((c) => c.id === tab.conversationId) ??
    runtime.byConversationId.get(runtimeId)?.detail?.summary
  // A row that names none is on the agent's default account.
  if (row) return instanceOf(tab.agentType, row.agent_instance)
  return pick ? instanceOf(tab.agentType, pick) : null
}
