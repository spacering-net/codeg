// Calls for `commands::history_transcript` (task A24): a conversation's
// history, or one native session's, as normalized items in the shapes a live
// transcript loads (`_API.md` "Live transcript → History"). New calls go here,
// not in `@/lib/api`; contract types come from `@/lib/agent-contract`.
import {
  type AgentInstanceId,
  type OlderCursor,
  type TranscriptPage,
  type TranscriptSnapshot,
  parseTranscriptPage,
  parseTranscriptSnapshot,
} from "@/lib/agent-contract"
import { type CallOptions, getTransport } from "@/lib/transport"
import type { AgentType } from "@/lib/types"

function snapshotOf(value: unknown): TranscriptSnapshot {
  const snapshot = parseTranscriptSnapshot(value)
  if (!snapshot) throw new Error("The backend sent an unreadable transcript")
  return snapshot
}

/**
 * A conversation's history as a client first loads it: the most recent turns
 * of every segment it was read as (a conversation that switched sources),
 * boundaries included. `older` pages back.
 */
export async function getConversationTranscript(
  conversationId: number,
  options?: CallOptions
): Promise<TranscriptSnapshot> {
  const value = await getTransport().call<unknown>(
    "conversation_history_transcript",
    { conversationId },
    options
  )
  return snapshotOf(value)
}

/**
 * Up to `limit` turns (the backend's default page when absent) of a
 * conversation's history before `cursor`. A cursor the history outgrew fails
 * with the stale-cursor error the live pages use: reload the snapshot.
 */
export async function getConversationTranscriptPage(
  conversationId: number,
  cursor: OlderCursor,
  limit?: number
): Promise<TranscriptPage> {
  const value = await getTransport().call<unknown>(
    "conversation_history_transcript_page",
    { conversationId, cursor, limit: limit ?? null }
  )
  const page = parseTranscriptPage(value)
  if (!page) throw new Error("The backend sent an unreadable transcript page")
  return page
}

/**
 * Every turn of a conversation's history before `cursor`, its items cut down
 * to what the message navigator lists. A stale cursor fails like a page's.
 */
export async function getConversationTranscriptOutline(
  conversationId: number,
  cursor: OlderCursor
): Promise<TranscriptPage> {
  const value = await getTransport().call<unknown>(
    "conversation_history_transcript_outline",
    { conversationId, cursor }
  )
  const outline = parseTranscriptPage(value)
  if (!outline) {
    throw new Error("The backend sent an unreadable transcript outline")
  }
  return outline
}

/**
 * The history of one native session with no conversation row (a sub-agent's
 * own session), read where `instance` keeps its history: the kind's default
 * instance when absent.
 */
export async function getSessionTranscript(
  agentType: AgentType,
  sessionId: string,
  instance?: AgentInstanceId
): Promise<TranscriptSnapshot> {
  const value = await getTransport().call<unknown>(
    "conversation_history_session_transcript",
    { agentType, sessionId, instance: instance ?? null }
  )
  return snapshotOf(value)
}
