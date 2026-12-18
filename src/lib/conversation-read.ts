import type { DbConversationSummary } from "@/lib/types"

type ReadFields = Pick<
  DbConversationSummary,
  "turn_ended_at" | "read_through_at"
>

/**
 * Whether a turn ended that the user has not seen: a turn end is on record and
 * the read watermark is unset or behind it. A conversation from before read
 * state has no turn end on record, so it reads as read. The backend's
 * `is_unread` (`crates/codeg-core/src/models/conversation.rs`) is the same
 * rule, held to the same table of cases.
 */
export function isUnread(row: ReadFields): boolean {
  const ended = row.turn_ended_at ?? null
  if (ended == null) return false
  const read = row.read_through_at ?? null
  return read == null || read < ended
}

function later(a: number | null | undefined, b: number | null | undefined) {
  if (a == null) return b ?? null
  if (b == null) return a
  return Math.max(a, b)
}

/**
 * `next` with the later of each read-state field. Both only ever move forward
 * on the server, so a summary fetched before a turn end or a read but
 * delivered after it must not move them back.
 */
export function withLaterReadState<T extends ReadFields>(
  prev: ReadFields,
  next: T
): T {
  const turnEndedAt = later(prev.turn_ended_at, next.turn_ended_at)
  const readThroughAt = later(prev.read_through_at, next.read_through_at)
  if (
    turnEndedAt === (next.turn_ended_at ?? null) &&
    readThroughAt === (next.read_through_at ?? null)
  ) {
    return next
  }
  return { ...next, turn_ended_at: turnEndedAt, read_through_at: readThroughAt }
}
