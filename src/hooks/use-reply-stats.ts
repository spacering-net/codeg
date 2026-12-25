"use client"

import { useEffect, useRef, useState } from "react"
import type { ItemId, TurnId } from "@/lib/agent-contract"
import { getReplyStats, type ReplyStats } from "@/lib/api/reply-stats"
import type { ClientTranscript } from "@/stores/conversation-runtime/transcript"

export type ReplyStatsByItem = ReadonlyMap<ItemId, ReplyStats>

/** When to read, each counted from the one before. The later one is for an
 *  agent that writes a reply's numbers down a while after it ended, and is
 *  left out once the newest reply has its own. */
const DELAYS_AT_OPEN_MS = [0, 4000]
const DELAYS_AFTER_TURN_MS = [1000, 3000]

const NO_STATS: ReplyStatsByItem = new Map()

function newestEndedTurn(transcript: ClientTranscript | null) {
  const turns = transcript?.turns ?? []
  for (let i = turns.length - 1; i >= 0; i -= 1) {
    if (turns[i].stop_reason !== undefined) return turns[i]
  }
  return null
}

function hasStats(
  transcript: ClientTranscript | null,
  turnId: TurnId,
  replies: readonly ReplyStats[]
): boolean {
  return replies.some(
    (reply) => transcript?.membership.get(reply.item_id) === turnId
  )
}

/** `replies` by item, keeping what they repeat of `before`: a reply whose
 *  numbers stand is not drawn again. */
function byItem(
  before: ReplyStatsByItem,
  replies: readonly ReplyStats[]
): ReplyStatsByItem {
  let same = before.size === replies.length
  const next = new Map<ItemId, ReplyStats>()
  for (const reply of replies) {
    const old = before.get(reply.item_id)
    if (old && JSON.stringify(old) === JSON.stringify(reply)) {
      next.set(reply.item_id, old)
    } else {
      same = false
      next.set(reply.item_id, reply)
    }
  }
  return same ? before : next
}

/**
 * What the replies of `transcript` cost and which models gave them, by the
 * item each is named by: read when the conversation is opened (or its
 * transcript comes from somewhere else) and each time a turn ends. A read
 * that fails leaves what there is.
 */
export function useReplyStats(
  conversationId: number | null,
  transcript: ClientTranscript | null
): ReplyStatsByItem {
  const [read, setRead] = useState<{
    conversationId: number | null
    stats: ReplyStatsByItem
  }>({ conversationId: null, stats: NO_STATS })
  const latest = useRef(transcript)
  useEffect(() => {
    latest.current = transcript
  }, [transcript])

  const loaded = transcript !== null
  const connectionId = transcript?.connectionId ?? null
  const ended = newestEndedTurn(transcript)
  const endedTurnId = ended?.turn_id ?? null
  // A relayed turn ends again, one attempt later.
  const endedAttempt = ended?.attempt ?? 0
  const opened = useRef<string | null>(null)
  useEffect(() => {
    if (conversationId === null || !loaded) return
    const source = `${conversationId}:${connectionId}`
    const delays =
      opened.current === source ? DELAYS_AFTER_TURN_MS : DELAYS_AT_OPEN_MS
    opened.current = source
    if (endedTurnId === null) return

    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const readAfter = (attempt: number) => {
      if (attempt >= delays.length) return
      timer = setTimeout(() => {
        void getReplyStats(conversationId, connectionId)
          .catch(() => null)
          .then((replies) => {
            if (stopped) return
            if (replies) {
              setRead((prev) => {
                const before =
                  prev.conversationId === conversationId ? prev.stats : NO_STATS
                const stats = byItem(before, replies)
                return stats === prev.stats ? prev : { conversationId, stats }
              })
              if (hasStats(latest.current, endedTurnId, replies)) return
            }
            readAfter(attempt + 1)
          })
      }, delays[attempt])
    }
    readAfter(0)
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [conversationId, connectionId, loaded, endedTurnId, endedAttempt])

  return read.conversationId === conversationId ? read.stats : NO_STATS
}
