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
}

export const useInboxStore = create<InboxState>(() => ({
  summary: null,
  failed: false,
  live: true,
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
  useInboxStore.setState({ summary, failed: false, live: true })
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
    if (seen === published) {
      useInboxStore.setState({ summary, failed: false, live: true })
    }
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

/** `summary` without the row of `id`: the backend's counts less that row's
 *  bucket — not the counts of what is left, since the list is capped and the
 *  counts are not (an inbox past the cap would drop to the cap at once). */
function withoutItem(summary: InboxSummary, id: number): InboxSummary {
  const gone = summary.items.find((item) => item.conversation_id === id)
  if (!gone) return summary
  const items = summary.items.filter((item) => item !== gone)
  const counts = { ...summary.counts }
  counts[gone.bucket] = Math.max(0, counts[gone.bucket] - 1)
  counts.badge = counts.needs_you + counts.cancelled
  return { items, counts }
}

/**
 * Mark a finished row's turn seen ("mark read", which is also "archive"):
 * gone from the list at once, and from every other client's when the
 * backend publishes the inbox again. Put back by a fetch if the backend
 * refused.
 */
export async function markInboxItemRead(item: InboxItem): Promise<void> {
  if (item.turn_ended_at == null) return
  const summary = useInboxStore.getState().summary
  if (summary) {
    useInboxStore.setState({
      summary: withoutItem(summary, item.conversation_id),
    })
  }
  try {
    await markConversationRead(item.conversation_id, item.turn_ended_at)
  } catch (err) {
    console.warn("[Inbox] mark read failed:", err)
    await refreshInbox()
    throw err
  }
}

/** Drop a row the person deleted, ahead of the backend's next publication. */
export function forgetInboxItem(id: number): void {
  const summary = useInboxStore.getState().summary
  if (summary) useInboxStore.setState({ summary: withoutItem(summary, id) })
}

/** Test-only. */
export function __resetInboxStoreForTests(): void {
  published = 0
  useInboxStore.setState({ summary: null, failed: false, live: true })
}
