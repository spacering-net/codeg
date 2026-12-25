"use client"

// Connection actions: connect requests, settle waits, connect-error helpers.

import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

export type ConnectRequest = {
  agentType: AgentType
  /** The account a draft starts on; absent, the agent's default one. A
   *  conversation with a row runs on the account its row names, whatever is
   *  asked here (see `requestedAccount`). */
  agentInstance?: AgentInstanceId
  workingDir?: string
  sessionId?: string
  // Persisted conversation id (when known) — drives the cross-client viewer
  // discovery gate in connect(). Not part of `sameConnectRequest` equality
  // (sessionId already distinguishes), but carried so a re-fired pending
  // request still runs discovery.
  conversationId?: number
}

export function sameConnectRequest(a: ConnectRequest, b: ConnectRequest) {
  return (
    a.agentType === b.agentType &&
    requestedAccount(a) === requestedAccount(b) &&
    (a.workingDir ?? null) === (b.workingDir ?? null) &&
    (a.sessionId ?? null) === (b.sessionId ?? null)
  )
}

/**
 * The account a connect asks the backend for: only a draft's pick, and only
 * when it is not the agent's default account. `undefined` for a conversation
 * with a row, which the backend opens on the account the row names.
 */
export function requestedAccount(
  request: Pick<
    ConnectRequest,
    "agentType" | "agentInstance" | "conversationId"
  >
): AgentInstanceId | undefined {
  if (request.conversationId != null && request.conversationId > 0) {
    return undefined
  }
  const { agentInstance } = request
  return agentInstance && agentInstance !== request.agentType
    ? agentInstance
    : undefined
}

/**
 * Whether a live connection runs on the account `request` asks for. One a
 * conversation's row decides is always the right one.
 */
export function connectionOnRequestedAccount(
  conn: { agentType: AgentType; agentInstance?: AgentInstanceId | null },
  request: ConnectRequest
): boolean {
  if (request.conversationId != null && request.conversationId > 0) return true
  return (
    (requestedAccount(request) ?? request.agentType) ===
    (conn.agentInstance ?? conn.agentType)
  )
}

/**
 * The account to ask for when a connection is rebuilt without its
 * conversation's id. Once a prompt went out, the session has a row, which the
 * backend finds by the session's id and whose account rules.
 */
export function accountToReopen(conn: {
  agentInstance?: AgentInstanceId | null
  hasPrompted: boolean
  sessionId: string | null
}): AgentInstanceId | undefined {
  if (conn.hasPrompted && conn.sessionId) return undefined
  return conn.agentInstance ?? undefined
}

/** `account` as a trailing argument: none at all for the default account. */
export function accountArgument(
  account: AgentInstanceId | undefined
): [] | [AgentInstanceId] {
  return account ? [account] : []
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

export function normalizeErrorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  return String(error)
}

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
