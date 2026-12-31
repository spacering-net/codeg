// Selectors and accessors over the runtime store.

import type {
  AgentRequest,
  Item,
  ItemId,
  SessionView,
} from "@/lib/agent-contract"
import type {
  ConversationRuntimeSession,
  ConversationRuntimeState,
  RuntimeActions,
  TimelineTurnView,
} from "@/stores/conversation-runtime/shape"
import { timelineViewOf } from "@/stores/conversation-runtime/timeline-view"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

// ─── Read helpers ────────────────────────────────────────────────────────
// Callbacks/effects read fresh state through `getState()` (no subscription);
// components subscribe via `useConversationRuntimeStore(selector)` instead.

/** Current runtime session for a conversation, or null. */
export function getRuntimeSession(
  conversationId: number
): ConversationRuntimeSession | null {
  return (
    useConversationRuntimeStore
      .getState()
      .byConversationId.get(conversationId) ?? null
  )
}

/** Resolve a runtime conversation id from an agent's external session id. */
export function getConversationIdByExternalIdFromStore(
  externalId: string
): number | null {
  return (
    useConversationRuntimeStore
      .getState()
      .conversationIdByExternalId.get(externalId) ?? null
  )
}

// ─── Selectors ───────────────────────────────────────────────────────────

/**
 * The message list's turns (see `timelineViewOf`). Reference-stable: the same
 * array while the conversation's transcript is unchanged, and the same
 * `TimelineTurnView` for a turn whose items are all unchanged.
 */
export function selectTimelineView(
  state: ConversationRuntimeState,
  conversationId: number
): TimelineTurnView[] {
  return timelineViewOf(state.byConversationId.get(conversationId))
}

const EMPTY_REQUESTS: AgentRequest[] = []

/** The conversation's open requests, oldest first; a stable empty array when
 *  there is none. */
export function selectOpenRequests(
  state: ConversationRuntimeState,
  conversationId: number
): AgentRequest[] {
  const requests =
    state.byConversationId.get(conversationId)?.transcript?.openRequests
  return requests && requests.length > 0 ? requests : EMPTY_REQUESTS
}

/** The conversation's row; null while it is a draft. */
export function selectRowId(
  state: ConversationRuntimeState,
  conversationId: number
): number | null {
  const session = state.byConversationId.get(conversationId)
  if (session?.dbConversationId != null) return session.dbConversationId
  return conversationId > 0 ? conversationId : null
}

/** The session state the transcript carries (retry, title, …), or null. */
export function selectSessionView(
  state: ConversationRuntimeState,
  conversationId: number
): SessionView | null {
  return state.byConversationId.get(conversationId)?.transcript?.session ?? null
}

/** One item of the conversation's transcript, or null. */
export function selectTranscriptItem(
  state: ConversationRuntimeState,
  conversationId: number,
  itemId: ItemId
): Item | null {
  const t = state.byConversationId.get(conversationId)?.transcript
  const pos = t?.index.get(itemId)
  return t && pos !== undefined ? t.items[pos] : null
}

/** The runtime conversation showing `connectionId`'s live transcript, or
 *  null when none does. */
export function selectConversationIdByConnection(
  state: ConversationRuntimeState,
  connectionId: string
): number | null {
  for (const [conversationId, session] of state.byConversationId) {
    if (session.transcript?.connectionId === connectionId) {
      return conversationId
    }
  }
  return null
}

/** Whether turns before the loaded ones can be paged in. */
export function selectHasOlder(
  state: ConversationRuntimeState,
  conversationId: number
): boolean {
  return (
    (state.byConversationId.get(conversationId)?.transcript?.older ?? null) !==
    null
  )
}

/** Stable action bundle — reference never changes (actions merge only the
 *  state slices, never `actions`), so consumers re-render zero times. */
export function useConversationRuntimeActions(): RuntimeActions {
  return useConversationRuntimeStore((s) => s.actions)
}
