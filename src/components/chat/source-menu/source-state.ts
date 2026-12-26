// Which source a surface's conversation, or draft, is on, and whether it can
// be sent on: worked out from what the stores hold.

import {
  conversationSourceOf,
  listedAs,
  sourceOfKind,
} from "@/components/agents/source-picker"
import type {
  AgentInstanceId,
  KindSources,
  OutReason,
  PickOutcome,
} from "@/lib/agent-contract"
import type { AgentType, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  selectSessionView,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { useConversationSourceStore } from "@/stores/conversation-source-store"
import { useDraftSourcesStore } from "@/stores/draft-sources-store"
import type { TabItem } from "@/stores/tab-store"

/** The sources of `kind` a folder is limited to, `null` for any. A worktree
 *  goes by its repository's limits. */
export function folderLimits(
  folders: readonly Pick<FolderDetail, "id" | "parent_id" | "source_limits">[],
  folderId: number | null,
  kind: AgentType
): AgentInstanceId[] | null {
  const byId = (id: number) => folders.find((folder) => folder.id === id)
  const folder = folderId === null ? undefined : byId(folderId)
  const holder = folder?.parent_id != null ? byId(folder.parent_id) : folder
  const limits = holder?.source_limits?.[kind]
  return limits && limits.length > 0 ? limits : null
}

/** Whether `source` is one of `limits` (`null`: any). */
export function isAllowed(
  current: KindSources,
  source: AgentInstanceId,
  limits: readonly AgentInstanceId[] | null
): boolean {
  if (limits === null) return true
  const id = listedAs(current, source)
  return limits.some((limit) => listedAs(current, limit) === id)
}

/** Why a draft can't start on `source`, or a conversation go on with it, which
 *  the user picked; it waits for another pick rather than going to one nobody
 *  chose. Taken at its word until the sources are read. */
export function sourceHoldOf(
  current: KindSources | null,
  source: AgentInstanceId,
  limits: readonly AgentInstanceId[] | null = null
): OutReason | null {
  if (current === null) return null
  const id = listedAs(current, source)
  const listed = current.sources.find((candidate) => candidate.id === id)
  if (!listed) return "removed"
  if (listed.enabled !== true) return "turned_off"
  if (listed.no_address) return "other"
  return isAllowed(current, id, limits) ? null : "not_in_this_folder"
}

/** Nothing is picked for a new conversation until the user does something. */
export function needsUser(outcome: PickOutcome | null): boolean {
  return outcome?.type === "ask_user" || outcome?.type === "no_source"
}

/** Whether a draft's connection was opened for another pick than `pick`: the
 *  one it is changing from. */
export function connectionOnOtherSource(
  conn: {
    connectionId: string | null
    agentType: AgentType | null
    agentInstance?: AgentInstanceId | null
  },
  pick: AgentInstanceId | undefined
): boolean {
  if (conn.connectionId == null || conn.agentType == null) return false
  return (conn.agentInstance ?? undefined) !== pick
}

/**
 * The source a tab's conversation is on, or its draft, as known now; `null`
 * while nothing says it: never a guess.
 */
export function sourceOfTab(
  tab: Pick<
    TabItem,
    "id" | "agentType" | "conversationId" | "runtimeConversationId"
  >
): AgentInstanceId | null {
  const { agentType, conversationId } = tab
  const pick = sourceOfKind(
    agentType,
    useDraftSourcesStore.getState().picks[tab.id]
  )
  const runtime = useConversationRuntimeStore.getState()
  const runtimeId = tab.runtimeConversationId ?? conversationId
  const said =
    runtimeId == null
      ? null
      : sourceOfKind(agentType, selectSessionView(runtime, runtimeId)?.instance)
  if (conversationId === null) return pick ?? said
  const read = useConversationSourceStore.getState().sources[conversationId]
  if (read) return read.instance
  if (said) return said
  const row =
    useAppWorkspaceStore
      .getState()
      .conversations.find((c) => c.id === conversationId) ??
    (runtimeId == null
      ? undefined
      : runtime.byConversationId.get(runtimeId)?.detail?.summary)
  return row ? conversationSourceOf(agentType, row.agent_instance) : pick
}
