/**
 * Runtime-store seeding for the message-list tests: a session in the store's
 * own shape, holding a transcript as a connection's snapshot would load it,
 * and the events that move it on.
 */
import type {
  AgentEvent,
  AgentRequest,
  Item,
  ItemStatus,
  TurnSummary,
} from "@/lib/agent-contract"
import {
  transcriptFromSnapshot,
  useConversationRuntimeStore,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"

/** The connection every fixture transcript follows. */
export const FIXTURE_CONNECTION = "conn-fixture"

/** A session with nothing loaded, as the store creates one. */
export function runtimeSession(
  conversationId: number,
  over: Partial<ConversationRuntimeSession> = {}
): ConversationRuntimeSession {
  return {
    conversationId,
    externalId: null,
    dbConversationId: conversationId,
    detail: null,
    detailLoading: false,
    detailError: null,
    acpLoadError: null,
    transcript: null,
    transcriptLoading: false,
    transcriptError: null,
    loadingOlderTurns: false,
    olderTurnsPrependEpoch: 0,
    optimisticTurns: [],
    syncState: "idle",
    activeTurnToken: null,
    sessionStats: null,
    pendingCleanup: false,
    ...over,
  }
}

/** A transcript holding `turns` and `items` (and `openRequests`),
 *  following `FIXTURE_CONNECTION`. A turn without a `stop_reason` is
 *  running. */
export function fixtureTranscript(
  turns: TurnSummary[],
  items: Item[],
  openRequests: AgentRequest[] = []
): NonNullable<ConversationRuntimeSession["transcript"]> {
  return transcriptFromSnapshot(
    {
      seq: 1,
      turns,
      items,
      ...(openRequests.length > 0 ? { open_requests: openRequests } : {}),
      session: {},
    },
    FIXTURE_CONNECTION
  )
}

/** Put `sessions` in the store, replacing whatever it held. */
export function seedRuntimeSessions(
  ...sessions: ConversationRuntimeSession[]
): void {
  useConversationRuntimeStore.setState({
    byConversationId: new Map(sessions.map((s) => [s.conversationId, s])),
  })
}

export function userItem(id: string, turnId: string, text: string): Item {
  return {
    id,
    turn_id: turnId,
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text }],
  }
}

export function replyItem(
  id: string,
  turnId: string,
  text: string,
  status: ItemStatus = "in_progress"
): Item {
  return { id, turn_id: turnId, status, type: "assistant_text", text }
}

let nextSeq = 100

/** Apply `events` to `conversationId`'s transcript, as the connection's
 *  intake does. */
export function applyFixtureEvents(
  conversationId: number,
  ...events: AgentEvent[]
): void {
  useConversationRuntimeStore.getState().actions.applyAgentEvents(
    conversationId,
    FIXTURE_CONNECTION,
    events.map((event) => ({ seq: (nextSeq += 1), event }))
  )
}

/** The events that end turn `turnId`, its `itemIds` settling first. */
export function completeTurnEvents(
  turnId: string,
  ...itemIds: string[]
): AgentEvent[] {
  return [
    ...itemIds.map(
      (item_id): AgentEvent => ({
        type: "item.close",
        item_id,
        status: "completed",
      })
    ),
    {
      type: "turn.completed",
      turn_id: turnId,
      attempt: 1,
      stop_reason: "end_turn",
    },
  ]
}
