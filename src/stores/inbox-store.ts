import { create } from "zustand"

import { getInboxSummary, markConversationRead } from "@/lib/api"
import type {
  InboxBucket,
  InboxCounts,
  InboxItem,
  InboxSummary,
} from "@/lib/types"

/**
 * The phone UI's inbox (plan §7.3): the whole summary as the backend last
 * published it on `inbox://changed`, or fetched it with `get_inbox_summary`
 * on start, on a reconnect and on coming back to the foreground. Every
 * publication is the whole inbox, so applying one is a replace.
 *
 * `InboxSync` (mounted once by the phone UI) keeps it current.
 */
interface InboxState {
  summary: InboxSummary | null
  /** The first fetch failed and nothing has arrived since. */
  failed: boolean
  /** The summary is what the computer says now. False for one kept from the
   *  last time, or from before the connection dropped: what "runs" in it
   *  may have ended long ago (the rows leave out what would tick). */
  live: boolean
  /** The turns this client marked read, by conversation: the end of the
   *  latest one. Ahead of the backend, which publishes the whole inbox while
   *  it is still working through them (and may deliver one from before a
   *  mark after it): none of those puts a turn read here back. Kept once the
   *  backend has them too — a turn read stays read. */
  readThrough: ReadonlyMap<number, number>
}

export const useInboxStore = create<InboxState>(() => ({
  summary: null,
  failed: false,
  live: true,
  readThrough: new Map(),
}))

export const INBOX_BUCKETS: readonly InboxBucket[] = [
  "needs_you",
  "running",
  "cancelled",
  "done",
]

// Live publications applied so far. A fetch keeps its answer only if none
// arrived while it was in flight: the publication is at least as new.
let published = 0

/** A publication of `inbox://changed`. */
export function applyInboxSummary(summary: InboxSummary): void {
  published += 1
  showSummary(summary)
}

/** Shows the computer's `summary`, less what was marked read here since. */
function showSummary(summary: InboxSummary): void {
  useInboxStore.setState((s) => ({
    summary: withoutRead(summary, s.readThrough),
    failed: false,
    live: true,
  }))
}

/** The connection dropped: the summary stays, as the last that was known. */
export function markInboxStale(): void {
  useInboxStore.setState({ live: false })
}

/** Shows the inbox this phone kept from the last time, until the computer's
 *  own arrives. */
export function restoreInboxSummary(summary: InboxSummary): void {
  if (useInboxStore.getState().summary !== null) return
  useInboxStore.setState({ summary, live: false })
}

/** Fetch the whole inbox again. Never throws. */
export async function refreshInbox(): Promise<void> {
  const seen = published
  try {
    const summary = await getInboxSummary()
    if (seen === published) showSummary(summary)
  } catch (err) {
    console.warn("[Inbox] fetch failed:", err)
    if (useInboxStore.getState().summary === null) {
      useInboxStore.setState({ failed: true })
    }
  }
}

/** The counts of `items`, as the backend computes them. */
export function inboxCountsOf(items: readonly InboxItem[]): InboxCounts {
  const counts: InboxCounts = {
    needs_you: 0,
    running: 0,
    cancelled: 0,
    done: 0,
    badge: 0,
  }
  for (const item of items) counts[item.bucket] += 1
  counts.badge = counts.needs_you + counts.cancelled
  return counts
}

/** `summary` without the rows `gone` picks: the backend's counts less those
 *  rows' buckets — not the counts of what is left, since the list is capped
 *  and the counts are not (an inbox past the cap would drop to the cap at
 *  once). */
function withoutItems(
  summary: InboxSummary,
  gone: (item: InboxItem) => boolean
): InboxSummary {
  const counts = { ...summary.counts }
  const items = summary.items.filter((item) => {
    if (!gone(item)) return true
    counts[item.bucket] = Math.max(0, counts[item.bucket] - 1)
    return false
  })
  if (items.length === summary.items.length) return summary
  counts.badge = counts.needs_you + counts.cancelled
  return { items, counts }
}

/** `summary` without the finished turns read up to `readThrough`. One that
 *  waits or runs is listed for that, read or not; so is a later turn. */
function withoutRead(
  summary: InboxSummary,
  readThrough: ReadonlyMap<number, number>
): InboxSummary {
  if (readThrough.size === 0) return summary
  return withoutItems(
    summary,
    (item) =>
      (item.bucket === "cancelled" || item.bucket === "done") &&
      item.turn_ended_at != null &&
      item.turn_ended_at <= (readThrough.get(item.conversation_id) ?? -1)
  )
}

/** A turn seen: its conversation, and when it ended. */
export interface SeenTurn {
  id: number
  turnEndedAt: number
}

/**
 * Mark finished turns seen ("mark read"): gone from the list at once, all
 * together, and from every other client's when the backend publishes the
 * inbox again. The ones the backend refused are put back by one fetch, and
 * the first refusal thrown.
 */
export async function markTurnsRead(turns: readonly SeenTurn[]): Promise<void> {
  if (turns.length === 0) return
  useInboxStore.setState((s) => {
    const readThrough = new Map(s.readThrough)
    for (const { id, turnEndedAt } of turns) {
      readThrough.set(id, Math.max(turnEndedAt, readThrough.get(id) ?? 0))
    }
    return {
      readThrough,
      summary: s.summary && withoutRead(s.summary, readThrough),
    }
  })
  const results = await Promise.allSettled(
    turns.map(({ id, turnEndedAt }) => markConversationRead(id, turnEndedAt))
  )
  const refused = turns.filter((_, i) => results[i].status === "rejected")
  if (refused.length === 0) return
  const { reason } = results.find(
    (r): r is PromiseRejectedResult => r.status === "rejected"
  )!
  console.warn("[Inbox] mark read failed:", reason)
  useInboxStore.setState((s) => {
    const readThrough = new Map(s.readThrough)
    for (const { id, turnEndedAt } of refused) {
      // Not when a later turn was marked since.
      if (readThrough.get(id) === turnEndedAt) readThrough.delete(id)
    }
    return { readThrough }
  })
  await refreshInbox()
  throw reason
}

/** Drop a row the person deleted, ahead of the backend's next publication. */
export function forgetInboxItem(id: number): void {
  const summary = useInboxStore.getState().summary
  if (!summary) return
  useInboxStore.setState({
    summary: withoutItems(summary, (item) => item.conversation_id === id),
  })
}

/** Test-only. */
export function __resetInboxStoreForTests(): void {
  published = 0
  useInboxStore.setState({
    summary: null,
    failed: false,
    live: true,
    readThrough: new Map(),
  })
}
