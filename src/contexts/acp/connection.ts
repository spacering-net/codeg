"use client"

// Connection actions: connect requests, settle waits, connect-error helpers.

import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

export type ConnectRequest = {
  agentType: AgentType
  /** The source picked by hand for a draft; absent, the backend picks one by
   *  the rules. A conversation with a row runs on the one its row names,
   *  whatever is asked here (see `requestedSource`). */
  agentInstance?: AgentInstanceId
  workingDir?: string
  sessionId?: string
  // Persisted conversation id (when known) — has connect() look up what the
  // conversation runs on, and whether that is live already.
  conversationId?: number
}

/** The conversation a connect is for, once it has a row; `null` for a draft. */
export function rowOf(
  request: Pick<ConnectRequest, "conversationId">
): number | null {
  const id = request.conversationId
  return id != null && id > 0 ? id : null
}

/** Whether both ask for the same connection. The agent a conversation with a
 *  row runs on is its row's to say, so two for the same one don't differ by
 *  the agent they name. */
export function sameConnectRequest(a: ConnectRequest, b: ConnectRequest) {
  const row = rowOf(a)
  return (
    ((row !== null && row === rowOf(b)) || a.agentType === b.agentType) &&
    requestedSource(a) === requestedSource(b) &&
    (a.workingDir ?? null) === (b.workingDir ?? null) &&
    (a.sessionId ?? null) === (b.sessionId ?? null)
  )
}

/**
 * The source a connect asks the backend for: only a draft's pick by hand.
 * `undefined` for a conversation with a row, which the backend opens on the
 * one the row names.
 */
export function requestedSource(
  request: Pick<ConnectRequest, "agentInstance" | "conversationId">
): AgentInstanceId | undefined {
  return rowOf(request) === null ? request.agentInstance : undefined
}

/**
 * Whether a live connection was opened for what `request` asks for. One a
 * conversation's row decides is always the right one.
 */
export function connectionOnRequestedSource(
  conn: { agentInstance?: AgentInstanceId | null },
  request: ConnectRequest
): boolean {
  if (rowOf(request) !== null) return true
  return requestedSource(request) === (conn.agentInstance ?? undefined)
}

/**
 * The source to ask for when a connection is rebuilt without its
 * conversation's id. Once a prompt went out, the session has a row, which the
 * backend finds by the session's id and whose source rules.
 */
export function sourceToReopen(conn: {
  agentInstance?: AgentInstanceId | null
  hasPrompted: boolean
  sessionId: string | null
}): AgentInstanceId | undefined {
  if (conn.hasPrompted && conn.sessionId) return undefined
  return conn.agentInstance ?? undefined
}

/** `source` as a trailing argument: none at all without a pick. */
export function sourceArgument(
  source: AgentInstanceId | undefined
): [] | [AgentInstanceId] {
  return source ? [source] : []
}

/**
 * How many times a user-driven `reconnect` will wait for an in-flight
 * `connect()` on the same key before giving up and rebuilding anyway. Small on
 * purpose: this only absorbs a connect that was already running (or the one
 * connect() itself re-dispatches for a superseded request), and a key that
 * keeps reconnecting on its own must not hang the button forever.
 */
export const MAX_RECONNECT_SETTLE_WAITS = 3
/**
 * How long each of those waits will hold. A connect settles by resolving its
 * IPC, so one that never answers would otherwise park the reconnect FOREVER —
 * and a wedged connect is the very state this button is clicked from. Generous
 * enough to cover a real agent spawn (the wait exists to let that finish);
 * expiring just returns the button to the user to try again.
 */
export const CONNECT_SETTLE_WAIT_TIMEOUT_MS = 15_000
/** How long a connect waits for the answer to one of its questions before it
 *  asks again: the backend has both at hand. */
export const CONNECT_QUESTION_TIMEOUT_MS = 15_000
/** How long a message that takes its conversation to another agent waits for
 *  its answer: that one is started first, and may ask the user something. */
export const SWITCH_ANSWER_TIMEOUT_MS = 10 * 60_000
/** A connection lost sooner than this after it was opened was ended by
 *  something, not left alone for too long. */
export const BRIEF_CONNECTION_MS = 30_000

type AlertedError = Error & { alerted: true }

export function createAlertedError(message: string): AlertedError {
  const error = new Error(message) as AlertedError
  error.alerted = true
  return error
}

export function isAlertedError(error: unknown): error is AlertedError {
  if (!error || typeof error !== "object") return false
  return (error as { alerted?: unknown }).alerted === true
}

/** A connect failure's notification key: one per surface. */
export function connectErrorNotificationKey(contextKey: string): string {
  return `acp-connect:${contextKey}`
}
