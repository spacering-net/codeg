// Calls for `commands::transcript` (task A2p2): a live connection's
// transcript and answering its requests (`_API.md` "Live transcript"). New
// calls go here, not in `@/lib/api`; contract types come from
// `@/lib/agent-contract`.
import {
  type AgentRequest,
  type EventEnvelope,
  type ItemId,
  type OlderCursor,
  type RequestAnswer,
  type RequestId,
  type RespondOutcome,
  type SnapshotSince,
  type TranscriptItems,
  type TranscriptPage,
  type TranscriptSnapshot,
  parseEventEnvelope,
  parseRequest,
  parseTranscriptItems,
  parseTranscriptPage,
  parseTranscriptSnapshot,
} from "@/lib/agent-contract"
import { extractAppCommandError } from "@/lib/app-error"
import { subscribe } from "@/lib/platform"
import { type CallOptions, getTransport } from "@/lib/transport"

/** The channel a connection's contract events go out on. */
export const AGENT_EVENT_CHANNEL = "agent://event"

/** The i18n key of a page asked with a cursor the transcript outgrew. */
export const STALE_TRANSCRIPT_CURSOR = "transcript.staleCursor"

/**
 * Whether `error` is a page asked with a stale cursor: the transcript was
 * reset or cut back since the cursor was handed out. Reload the snapshot.
 */
export function isStaleTranscriptCursor(error: unknown): boolean {
  return extractAppCommandError(error)?.i18n_key === STALE_TRANSCRIPT_CURSOR
}

export interface SnapshotOptions extends CallOptions {
  /** How far the caller has the transcript already: the snapshot may then be
   *  what changed after that alone, which its `changes` say. */
  since?: SnapshotSince
}

/**
 * The transcript as a client first loads it. Apply only the
 * `agent://event` envelopes with a `seq` after `snapshot.seq`, and reload on
 * a gap.
 */
export async function getTranscriptSnapshot(
  connectionId: string,
  options?: SnapshotOptions
): Promise<TranscriptSnapshot> {
  const { since, ...call }: SnapshotOptions = options ?? {}
  const value = await getTransport().call<unknown>(
    "conversation_transcript_snapshot",
    since ? { connectionId, since } : { connectionId },
    options && call
  )
  const snapshot = parseTranscriptSnapshot(value)
  if (!snapshot) throw new Error("The backend sent an unreadable transcript")
  return snapshot
}

/**
 * The turns before `cursor`: `limit` of them, or as many as a first load has.
 * A stale cursor fails ({@link isStaleTranscriptCursor}).
 */
export async function getTranscriptPage(
  connectionId: string,
  cursor: OlderCursor,
  limit?: number
): Promise<TranscriptPage> {
  const value = await getTransport().call<unknown>(
    "conversation_transcript_page",
    { connectionId, cursor, limit: limit ?? null }
  )
  const page = parseTranscriptPage(value)
  if (!page) throw new Error("The backend sent an unreadable transcript page")
  return page
}

/**
 * Every turn before `cursor`, its items cut down to what the message
 * navigator lists. A stale cursor fails like a page's.
 */
export async function getTranscriptOutline(
  connectionId: string,
  cursor: OlderCursor
): Promise<TranscriptPage> {
  const value = await getTransport().call<unknown>(
    "conversation_transcript_outline",
    { connectionId, cursor }
  )
  const outline = parseTranscriptPage(value)
  if (!outline) {
    throw new Error("The backend sent an unreadable transcript outline")
  }
  return outline
}

/**
 * The items `itemIds` name, whole: the tool calls a snapshot or a page
 * trimmed. An answer has only so many of them; its `rest` is to be asked for
 * again.
 */
export async function getTranscriptItems(
  connectionId: string,
  itemIds: readonly ItemId[]
): Promise<TranscriptItems> {
  const value = await getTransport().call<unknown>(
    "conversation_transcript_items",
    { connectionId, itemIds }
  )
  const answer = parseTranscriptItems(value)
  if (!answer) throw new Error("The backend sent unreadable transcript items")
  return answer
}

/**
 * Answer the open request `requestId` as the user. `already_resolved`:
 * another answer won; `gone`: the request went away first. A question the
 * backend keeps (`isKeptQuestion`) goes by its id alone.
 */
export async function respondToRequest(
  connectionId: string,
  requestId: RequestId,
  answer: RequestAnswer
): Promise<RespondOutcome> {
  return getTransport().call<RespondOutcome>("conversation_request_respond", {
    connectionId,
    requestId,
    answer,
  })
}

/**
 * The questions `conversationId` asked with Codeg's own tool that the user
 * hasn't answered, the oldest first: also while it has no connection.
 */
export async function listPendingQuestions(
  conversationId: number
): Promise<AgentRequest[]> {
  const value = await getTransport().call<unknown>("list_pending_questions", {
    conversationId,
  })
  if (!Array.isArray(value)) return []
  return value
    .map(parseRequest)
    .filter((request): request is AgentRequest => request !== null)
}

/**
 * Every connection's contract events, as they go out. Envelopes that don't
 * read as one are skipped. Returns the unsubscribe function, effective at
 * once.
 */
export function subscribeAgentEvents(
  cb: (envelope: EventEnvelope) => void
): () => void {
  let cancelled = false
  let off: (() => void) | undefined
  subscribe<unknown>(AGENT_EVENT_CHANNEL, (payload) => {
    if (cancelled) return
    const envelope = parseEventEnvelope(payload)
    if (envelope) cb(envelope)
  })
    .then((unsubscribe) => {
      if (cancelled) unsubscribe()
      else off = unsubscribe
    })
    .catch(() => {})
  return () => {
    cancelled = true
    off?.()
  }
}
