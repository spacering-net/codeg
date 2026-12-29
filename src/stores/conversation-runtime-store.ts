/**
 * Conversation-runtime shared state as a Zustand store — the per-conversation
 * session map: the conversation row (summary, title, stats), the transcript the
 * message list shows (a `TranscriptSnapshot` with the live `agent://event`s
 * applied on top, or the history read through the same shapes), the prompts
 * this client sent and the transcript doesn't hold yet, and sync state.
 *
 * Components subscribe to the narrowest slice — their own session
 * (`byConversationId.get(id)`) or derived timeline (`selectTimelineView`) — so
 * an unrelated conversation's stream doesn't re-render them; callbacks read
 * fresh state via `useConversationRuntimeStore.getState()`.
 *
 * The thin `ConversationRuntimeProvider` / `useConversationRuntime()` shim in
 * `contexts/conversation-runtime-context.tsx` re-exports this module for
 * backwards compatibility.
 */

// Split by area under `stores/conversation-runtime/`; this path re-exports it.

export { TAIL_TURNS_DEFAULT } from "@/stores/conversation-runtime/shape"
export type {
  AgentEventBatchEntry,
  ConversationSyncState,
  ConversationRuntimeSession,
  ConversationRuntimeState,
  LoadOutcome,
  OptimisticTurn,
  PromptRewriteRecord,
  ViewerUserTurnMarks,
  PromptExtensionMark,
  RuntimeActions,
  ConversationRuntimeContextValue,
  TimelineTurnView,
} from "@/stores/conversation-runtime/shape"
export {
  transcriptFromSnapshot,
  mergeChanges,
  isRebindUnsure,
  prependPage,
  applyAgentEvent,
  applyAgentEvents,
  replaceItems,
} from "@/stores/conversation-runtime/transcript"
export type { ClientTranscript } from "@/stores/conversation-runtime/transcript"
export {
  userTurnExtensionFieldsOf,
  promptExtensionMarkOf,
} from "@/stores/conversation-runtime/user-turns"
export { sessionHoldsActiveTurns } from "@/stores/conversation-runtime/requests"
export {
  EMPTY_TIMELINE_VIEW,
  OPTIMISTIC_KEY_PREFIX,
} from "@/stores/conversation-runtime/timeline-view"
export {
  useConversationRuntimeStore,
  releaseRuntimeSession,
  claimRuntimeSession,
  holdRuntimeSession,
  resetConversationRuntimeStore,
  setLiveTranscriptDriver,
} from "@/stores/conversation-runtime/store"
export type { LiveTranscriptDriver } from "@/stores/conversation-runtime/store"
export {
  getRuntimeSession,
  getConversationIdByExternalIdFromStore,
  selectTimelineView,
  selectOpenRequests,
  selectSessionView,
  selectTranscriptItem,
  selectHasOlder,
  selectConversationIdByConnection,
  useConversationRuntimeActions,
} from "@/stores/conversation-runtime/selectors"
