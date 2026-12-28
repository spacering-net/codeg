"use client"

// Connection store API, its React context and the consumer hooks.

import { createContext, useContext, type ReactNode } from "react"
import type { AgentType } from "@/lib/types"
import type { AttentionIndex } from "@/lib/conversation-attention"
import type { ConnectionState, ConnectionsMap } from "@/contexts/acp/types"

// ── Ref-based store (replaces useReducer + Context) ──

/**
 * A `connect()` that has started but has not yet produced a store entry (on a
 * reconnect the dropped connection's entry is still there meanwhile).
 *
 * The whole establishment leg — agent spawn, ACP `initialize`, then
 * `session/resume|load|new` — happens inside ONE `await acpConnect(...)`, and
 * `CONNECTION_CREATED` (the action that first writes `status: "connecting"`)
 * only runs after it resolves. For a historical conversation that await is the
 * SLOW part (seconds to a minute; see the agent-side resume cost), so without
 * this the UI spent the entire wait reading `status === null` — indistinguishable
 * from "nothing is happening": no composer placeholder, no loading cue, no
 * status-bar task, a "disconnected" heart.
 *
 * Kept OUT of `ConnectionsMap` deliberately: there is no connection yet (no id,
 * no session, nothing to route events to), and every reducer/sweep that walks
 * that map would have to learn about a half-entry. It is a separate, reactive
 * side table read only by `useConnection` (which reports it as `connecting`)
 * and the composer's status chip.
 *
 * It names what the surface is waiting FOR: when a newer `connect()` is parked
 * behind the one in flight (a draft switching agents while it connects), it is
 * that newest request, which the in-flight call only runs ahead of.
 */
export interface ConnectPendingInfo {
  agentType: AgentType
  workingDir: string | null
}

/**
 * Why the last `connect()` for a key failed: the error state of that
 * surface's connection-status heart, and what keeps its notification's Retry
 * live (see `notifyConnectError`).
 *
 * Same side-table shape as `ConnectPendingInfo`, for the same reason: a failed
 * connect never produced a `ConnectionsMap` entry, so there is no
 * `ConnectionState` to hang the failure on. Set by `connect()` alongside the
 * notification; cleared, and its toast dismissed, when the next attempt
 * starts, when the key is disconnected, or on `disconnectAll`.
 */
export interface ConnectErrorInfo {
  agentType: AgentType
  /** One line naming what failed ("Codex connection failed", "Claude Code's
   *  ACP adapter is not installed"). */
  title: string
  /** Why, when there is more to say than the title. */
  detail: string | null
  /** The fix lives in Settings → Agents (install, enable, configure). */
  opensAgentSettings: boolean
  /** The agent would not open the session: the load-error banner says it, as
   *  it does from a connection's `loadError` where there is an entry. */
  loadFailure?: { message: string; command: string | null }
}

export interface InternalStore {
  connections: ConnectionsMap
  /** contextKey → the in-flight `connect()` for it, or the newest request
   *  parked behind it (see ConnectPendingInfo). */
  connectPending: Map<string, ConnectPendingInfo>
  /** contextKey → why its last `connect()` failed (see ConnectErrorInfo). */
  connectErrors: Map<string, ConnectErrorInfo>
  activeKey: string | null
  keyListeners: Map<string, Set<() => void>>
  activeKeyListeners: Set<() => void>
  /** Which persisted conversations are parked on the user right now, folded
   *  from every connection this window holds (see `conversation-attention`).
   *  Derived, never persisted: it is a property of live connections, not of the
   *  conversation row. Kept here rather than recomputed per subscriber because
   *  the sidebar asks about every row it draws. */
  attention: AttentionIndex
  attentionListeners: Set<() => void>
}

// ── Store API for consumers ──

export interface ConnectionStoreApi {
  getConnection(key: string): ConnectionState | undefined
  /** The in-flight `connect()` for this key (or the newest request parked
   *  behind it), or undefined when none is. The returned object is
   *  reference-stable until the next change, so it is safe as a
   *  `useSyncExternalStore` snapshot. */
  getConnectPending(key: string): ConnectPendingInfo | undefined
  /** Why the last `connect()` for this key failed, or undefined. Reference-
   *  stable until the next change, like `getConnectPending`. */
  getConnectError(key: string): ConnectErrorInfo | undefined
  getActiveKey(): string | null
  subscribeKey(key: string, cb: () => void): () => void
  subscribeActiveKey(cb: () => void): () => void
  /**
   * Which persisted conversations are parked on a decision the user has to make
   * (see `conversation-attention`), for a surface that marks a whole list at
   * once (the sidebar). Reference-stable between changes, so it is safe as a
   * `useSyncExternalStore` snapshot; subscribe ONCE at the list level and pass
   * each row the boolean it needs rather than subscribing per row.
   *
   * Only conversations this window holds a connection for are in it. A session
   * started by an automation or `codeg-cli` in another process, never opened
   * here, is unknown to this client and never marked.
   */
  getAttention(): AttentionIndex
  subscribeAttention(cb: () => void): () => void
}

const ConnectionStoreContext = createContext<ConnectionStoreApi | null>(null)

export function useConnectionStore(): ConnectionStoreApi {
  const ctx = useContext(ConnectionStoreContext)
  if (!ctx) {
    throw new Error(
      "useConnectionStore must be used within AcpConnectionsProvider"
    )
  }
  return ctx
}

/**
 * A fixed store in place of `AcpConnectionsProvider` — for surfaces that render
 * chat cards outside a workspace (the activity gallery page, component tests).
 */
export function StaticConnectionStoreProvider({
  store,
  children,
}: {
  store: ConnectionStoreApi
  children: ReactNode
}) {
  return (
    <ConnectionStoreContext.Provider value={store}>
      {children}
    </ConnectionStoreContext.Provider>
  )
}

/** The store, or `null` outside `AcpConnectionsProvider` — for a card that
 *  renders fine without live state and only enriches itself when it has some
 *  (the `get_delegation_status` row). */
export function useOptionalConnectionStore(): ConnectionStoreApi | null {
  return useContext(ConnectionStoreContext)
}

export { ConnectionStoreContext }
