"use client"

import { useEffect, useRef, useState } from "react"
import type { ItemId, TurnId } from "@/lib/agent-contract"
import { getReplyStats, type ReplyStats } from "@/lib/api/reply-stats"
import type { ConnectionStatus } from "@/lib/types"
import type { ClientTranscript } from "@/stores/conversation-runtime/transcript"

export type ReplyStatsByItem = ReadonlyMap<ItemId, ReplyStats>

/** When to read, each counted from the one before. The later one is for an
 *  agent that writes a reply's numbers down a while after it ended, and is
 *  left out once the newest reply has its own. */
const DELAYS_AT_OPEN_MS = [0, 4000]
const DELAYS_AFTER_TURN_MS = [1000, 3000]
/** A history's: long enough to know whether a connection is coming up, which
 *  only starts once the conversation is there. */
const DELAYS_OF_HISTORY_MS = [1000, 4000]
/** How much longer a history waits for a connection that does. Its own copy
 *  replaces the history, and the numbers are read by that one's items then;
 *  an agent may take far longer to start, though. */
const LIVE_COPY_WAIT_MS = 4000

const NO_STATS: ReplyStatsByItem = new Map()

/** Whether the connection's own copy of the conversation is on its way. */
function isLiveCopyComing(status: ConnectionStatus | null | undefined) {
  return (
    status === "connecting" || status === "connected" || status === "prompting"
  )
}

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
 *
 * Every read goes through the agent's whole session file, so a history that
 * the connection of `connStatus` is about to replace waits for it.
 */
export function useReplyStats(
  conversationId: number | null,
  transcript: ClientTranscript | null,
  connStatus: ConnectionStatus | null | undefined
): ReplyStatsByItem {
  const [read, setRead] = useState<{
    conversationId: number | null
    stats: ReplyStatsByItem
  }>({ conversationId: null, stats: NO_STATS })
  const latest = useRef(transcript)
  const latestStatus = useRef(connStatus)
  useEffect(() => {
    latest.current = transcript
    latestStatus.current = connStatus
  }, [transcript, connStatus])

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
      connectionId === null
        ? DELAYS_OF_HISTORY_MS
        : opened.current === source
          ? DELAYS_AFTER_TURN_MS
          : DELAYS_AT_OPEN_MS
    opened.current = source
    if (endedTurnId === null) return

    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    let mayWait = connectionId === null
    const readAfter = (attempt: number, delay = delays[attempt]) => {
      if (attempt >= delays.length) return
      timer = setTimeout(() => {
        if (mayWait && isLiveCopyComing(latestStatus.current)) {
          mayWait = false
          readAfter(attempt, LIVE_COPY_WAIT_MS)
          return
        }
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
      }, delay)
    }
    readAfter(0)
    return () => {
      stopped = true
      clearTimeout(timer)
    }
  }, [conversationId, connectionId, loaded, endedTurnId, endedAttempt])

  return read.conversationId === conversationId ? read.stats : NO_STATS
}
