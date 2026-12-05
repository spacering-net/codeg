import type { HandoffResult } from "@/lib/api"
import type { AgentType } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore } from "@/stores/tab-store"

export interface HandoffTabAcpActions {
  disconnect: (contextKey: string) => Promise<boolean>
  clearAcpLoadError: (contextKey: string) => void
  adoptOwnedConnection: (params: {
    contextKey: string
    connectionId: string
    agentType: AgentType
    agentAccountId: string | null
    workingDir: string
    sessionId: string
    conversationId: number
  }) => Promise<void>
}

export interface HandoffTabRuntimeActions {
  setExternalId: (runtimeId: number, externalId: string) => void
  refetchDetail: (runtimeId: number) => void
}

/**
 * Re-adopt an in-place hand-off result on the existing conversation tab.
 * Keeps the tab id, draft, pin, and split position instead of opening a
 * duplicate tab.
 */
export async function applyHandoffResultInTab({
  conversationId,
  result,
  title,
  acp,
  runtime,
}: {
  conversationId: number
  result: HandoffResult
  title?: string | null
  acp: HandoffTabAcpActions
  runtime: HandoffTabRuntimeActions
}): Promise<void> {
  const tabs = useTabStore.getState()
  let tab = tabs.rawTabs.find((item) => item.conversationId === conversationId)
  if (!tab) {
    tabs.openTab(
      result.folderId,
      conversationId,
      result.toAgentType,
      false,
      title ?? undefined
    )
    tab = useTabStore
      .getState()
      .rawTabs.find((item) => item.conversationId === conversationId)
  }
  const runtimeId = tab?.runtimeConversationId ?? conversationId
  runtime.setExternalId(runtimeId, result.externalId)
  if (tab) {
    await acp.disconnect(tab.id)
    acp.clearAcpLoadError(tab.id)
    await acp.adoptOwnedConnection({
      contextKey: tab.id,
      connectionId: result.connectionId,
      agentType: result.toAgentType,
      agentAccountId: result.agentAccountId,
      workingDir: result.workingDir,
      sessionId: result.externalId,
      conversationId,
    })
    tabs.bindConversationTab(
      tab.id,
      conversationId,
      result.toAgentType,
      title ?? tab.title,
      tab.runtimeConversationId,
      result.folderId,
      result.workingDir
    )
  }
  await useAppWorkspaceStore.getState().refreshConversations()
  runtime.refetchDetail(runtimeId)
}
