"use client"

import { useCallback, useSyncExternalStore } from "react"
import { listAskConversations, listCheckConversations } from "@/lib/api"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import {
  CONVERSATION_CHANGED_EVENT,
  type ConversationChange,
  type DbConversationSummary,
} from "@/lib/types"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** The kinds of conversation a conversation lists as its own in Session
 *  Details: its asks, and the personal agent's checks of its messages. */
export type LinkedConversationKind = "ask" | "check"

function listOf(
  kind: LinkedConversationKind,
  parentId: number
): Promise<DbConversationSummary[]> {
  return kind === "check"
    ? listCheckConversations(parentId)
    : listAskConversations(parentId)
}

/** Newest first, id as the tie-break — the backend's `list_ask_children`
 *  order, so a row added live lands where a refetch would put it. */
function byCreatedAtDesc(
  a: DbConversationSummary,
  b: DbConversationSummary
): number {
  if (a.created_at > b.created_at) return -1
  if (a.created_at < b.created_at) return 1
  return b.id - a.id
}

/**
 * Fold one `conversation://changed` event into `parentId`'s ask list (or,
 * given `kind`, its check list).
 *
 * - An upsert naming `parentId` inserts or replaces the row.
 * - An upsert of a listed row that no longer names it — unlinked into an
 *   ordinary conversation — drops it.
 * - A delete drops the row; a status change patches it.
 *
 * Returns `rows` itself when the event doesn't touch the list, so a caller's
 * state setter bails out of the re-render.
 */
export function applyAskConversationChange(
  rows: readonly DbConversationSummary[],
  parentId: number,
  change: ConversationChange,
  kind: LinkedConversationKind = "ask"
): readonly DbConversationSummary[] {
  if (change.kind === "upsert") {
    const { summary } = change
    const index = rows.findIndex((row) => row.id === summary.id)
    if (summary.kind === kind && summary.parent_id === parentId) {
      const next = rows.slice()
      if (index < 0) next.push(summary)
      else next[index] = summary
      return next.sort(byCreatedAtDesc)
    }
    if (index < 0) return rows
    return rows.filter((row) => row.id !== summary.id)
  }
  const index = rows.findIndex((row) => row.id === change.id)
  if (index < 0) return rows
  if (change.kind === "deleted") {
    return rows.filter((row) => row.id !== change.id)
  }
  if (rows[index].status === change.status) return rows
  const next = rows.slice()
  next[index] = { ...rows[index], status: change.status }
  return next
}

interface LinkedEntry {
  kind: LinkedConversationKind
  parentId: number
  rows: readonly DbConversationSummary[] | null
  listeners: Set<() => void>
  early: ConversationChange[] | null
  inFlight: boolean
  reloadRequested: boolean
  disposed: boolean
  unlisten?: () => void
  offReconnect?: (() => void) | null
}

const entries = new Map<string, LinkedEntry>()
const noopSubscribe = () => () => {}
const getNullSnapshot = (): readonly DbConversationSummary[] | null => null

function entryKey(kind: LinkedConversationKind, parentId: number): string {
  return `${kind}:${parentId}`
}

function notifyEntry(entry: LinkedEntry): void {
  for (const listener of entry.listeners) listener()
}

function loadEntry(entry: LinkedEntry): void {
  if (entry.disposed) return
  if (entry.inFlight) {
    entry.reloadRequested = true
    return
  }
  entry.inFlight = true
  // Events that land before the fetch answers are replayed onto it: the
  // fetch may have read the table before an ask created meanwhile.
  entry.early = entry.early ?? []
  listOf(entry.kind, entry.parentId)
    .then((fetched) => {
      if (entry.disposed) return
      let rows: readonly DbConversationSummary[] = fetched
      for (const change of entry.early ?? []) {
        rows = applyAskConversationChange(
          rows,
          entry.parentId,
          change,
          entry.kind
        )
      }
      entry.early = null
      entry.inFlight = false
      entry.rows = rows
      notifyEntry(entry)
      if (entry.reloadRequested) {
        entry.reloadRequested = false
        loadEntry(entry)
      }
    })
    .catch((error: unknown) => {
      if (entry.disposed) return
      console.error(`[${entry.kind}-conversations] list failed:`, error)
      entry.early = null
      entry.inFlight = false
      if (entry.rows == null) {
        entry.rows = []
        notifyEntry(entry)
      }
      if (entry.reloadRequested) {
        entry.reloadRequested = false
        loadEntry(entry)
      }
    })
}

function createEntry(
  kind: LinkedConversationKind,
  parentId: number
): LinkedEntry {
  const entry: LinkedEntry = {
    kind,
    parentId,
    rows: null,
    listeners: new Set(),
    early: [],
    inFlight: false,
    reloadRequested: false,
    disposed: false,
  }
  void subscribe<ConversationChange>(CONVERSATION_CHANGED_EVENT, (change) => {
    if (entry.disposed) return
    if (entry.early) {
      entry.early.push(change)
      return
    }
    if (entry.rows == null) return
    const next = applyAskConversationChange(
      entry.rows,
      entry.parentId,
      change,
      entry.kind
    )
    if (next !== entry.rows) {
      entry.rows = next
      notifyEntry(entry)
    }
  })
    .then((dispose) => {
      if (entry.disposed) dispose()
      else entry.unlisten = dispose
    })
    .catch(() => {})
  try {
    entry.offReconnect = onTransportReconnect(() => loadEntry(entry))
  } catch {
    // Ignore when no transport is attached (tests / static render).
  }
  loadEntry(entry)
  return entry
}

export function resetLinkedConversationsCache(): void {
  for (const entry of entries.values()) {
    entry.disposed = true
    entry.unlisten?.()
    entry.offReconnect?.()
  }
  entries.clear()
}

registerBackendScopedStoreReset(resetLinkedConversationsCache)

/**
 * The ask conversations of `parentId` (a persisted conversation's id), newest
 * first, kept live: rows created, renamed, unlinked or deleted anywhere reach
 * the list through `conversation://changed`, and a transport reconnect (which
 * drops the events sent while it was down) re-fetches.
 *
 * `null` while the first fetch is in flight, or when there is no parent.
 */
export function useAskConversations(
  parentId: number | null
): readonly DbConversationSummary[] | null {
  return useLinkedConversations(parentId, "ask")
}

/** The check conversations of `parentId`, kept live the way
 *  {@link useAskConversations} keeps its asks. */
export function useCheckConversations(
  parentId: number | null
): readonly DbConversationSummary[] | null {
  return useLinkedConversations(parentId, "check")
}

/** `parentId`'s asks or its checks, by `kind` (see
 *  {@link useAskConversations}). Shares a single fetch and live subscription
 *  per `(kind, parentId)` across concurrent consumers. */
export function useLinkedConversations(
  parentId: number | null,
  kind: LinkedConversationKind
): readonly DbConversationSummary[] | null {
  const key = parentId == null ? null : entryKey(kind, parentId)
  const subscribeStore = useCallback(
    (onStoreChange: () => void) => {
      if (key == null || parentId == null) return () => {}
      let entry = entries.get(key)
      if (!entry) {
        entry = createEntry(kind, parentId)
        entries.set(key, entry)
      }
      const ownedEntry = entry
      ownedEntry.listeners.add(onStoreChange)
      return () => {
        ownedEntry.listeners.delete(onStoreChange)
        if (ownedEntry.listeners.size === 0) {
          ownedEntry.disposed = true
          ownedEntry.unlisten?.()
          ownedEntry.offReconnect?.()
          if (entries.get(key) === ownedEntry) {
            entries.delete(key)
          }
        }
      }
    },
    [key, kind, parentId]
  )
  const getSnapshot = useCallback(
    () => (key == null ? null : (entries.get(key)?.rows ?? null)),
    [key]
  )
  return useSyncExternalStore(
    key == null ? noopSubscribe : subscribeStore,
    getSnapshot,
    getNullSnapshot
  )
}
