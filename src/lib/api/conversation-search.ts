// `conversation_search*` and `conversation_find` (`commands::conversation_search`):
// the search over titles and what conversations say. The types mirror
// `codeg-core/src/models/conversation_search.rs`.
import type { ItemId } from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"
import type { AgentType, DbConversationSummary } from "@/lib/types"

/** The match in an excerpt stands between these. */
export const MARK_OPEN = "\u0002"
export const MARK_CLOSE = "\u0003"

/** Payload: {@link ConversationSearchStatus}, at most once a second. */
export const CONVERSATION_SEARCH_STATUS_EVENT = "conversation-search://status"

export interface ConversationSearchQuery {
  query: string
  /** All folders when null or empty. */
  folder_ids?: number[] | null
  /** All agents when null or empty. */
  agent_types?: AgentType[] | null
  limit?: number | null
}

/** Whose words a message is; `prompt`: what Codeg sent for a task, an
 *  automation or an assistant. */
export type SearchRole = "owner" | "agent" | "prompt"

export interface ConversationSearchMatch {
  /** Names the message to {@link locateConversationMatch}. */
  match_id: number
  role: SearchRole
  excerpt: string
  at: string
}

export interface ConversationSearchHit {
  conversation: DbConversationSummary
  title_matched: boolean
  /** Null when only the title has the words. */
  best: ConversationSearchMatch | null
  /** The messages that have them. */
  matches: number
}

export interface ConversationSearchStatus {
  enabled: boolean
  /** Many conversations are still to be read: results may be missing. */
  building: boolean
  done: number
  total: number
}

export interface ConversationSearchResults {
  hits: ConversationSearchHit[]
  /** More conversations match than are listed. */
  more: boolean
  status: ConversationSearchStatus
}

/** Where a message stands in the transcript that is shown. */
export interface ConversationPlace {
  /** Counts turns from the start, as `OlderCursor.before` does. */
  turn_index: number
  item_id: ItemId
}

export interface ConversationFindMatch {
  place: ConversationPlace
  role: Exclude<SearchRole, "prompt">
  /** How often the message has the words. */
  count: number
}

export function searchConversations(
  query: ConversationSearchQuery
): Promise<ConversationSearchResults> {
  return getTransport().call("conversation_search", { query })
}

/**
 * Where the matched message stands in the transcript of `connectionId`, or in
 * the conversation's history when null; null when it isn't in it any more.
 */
export function locateConversationMatch(
  conversationId: number,
  matchId: number,
  connectionId: string | null
): Promise<ConversationPlace | null> {
  return getTransport().call("conversation_search_locate", {
    conversationId,
    matchId,
    connectionId,
  })
}

export function getConversationSearchStatus(): Promise<ConversationSearchStatus> {
  return getTransport().call("conversation_search_status")
}

/** Off, what was kept is dropped: for good where the agent's own transcript
 *  is gone. */
export function setConversationSearchEnabled(
  enabled: boolean
): Promise<ConversationSearchStatus> {
  return getTransport().call("conversation_search_set_enabled", { enabled })
}

/** The messages of the shown transcript that have `query`, oldest first. */
export function findInConversation(
  conversationId: number,
  query: string,
  connectionId: string | null
): Promise<ConversationFindMatch[]> {
  return getTransport().call("conversation_find", {
    conversationId,
    query,
    connectionId,
  })
}
