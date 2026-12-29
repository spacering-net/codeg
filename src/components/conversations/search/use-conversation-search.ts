"use client"

import { useEffect, useRef, useState } from "react"
import {
  CONVERSATION_SEARCH_STATUS_EVENT,
  getConversationSearchStatus,
  type ConversationSearchHit,
  type ConversationSearchStatus,
} from "@/lib/api/conversation-search"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { AgentType } from "@/lib/types"
import { searchOnce, type SearchAnswer } from "./search-once"

const SEARCH_DEBOUNCE_MS = 300

const NO_HITS: ConversationSearchHit[] = []

export interface ConversationSearchInput {
  query: string
  /** null: all folders. */
  folderIds: number[] | null
  agentType: AgentType | null
  /** Off, nothing new is searched for and what was found stays: while the
   *  search is out of sight, and in the middle of an IME composition. */
  enabled: boolean
}

export interface ConversationSearchOutput {
  /** What the last search found, until the next one is answered. */
  hits: ConversationSearchHit[]
  more: boolean
  /** null until the first answer, and with a server that has no content search. */
  status: ConversationSearchStatus | null
  /** The input has no answer yet. */
  searching: boolean
  failed: boolean
}

interface Answer extends SearchAnswer {
  /** The input it is for. */
  asked: string
  failed: boolean
}

/**
 * The search over titles and what conversations say, as one types: 300 ms
 * after the last change, and only the newest input is answered. With an agent
 * and no words it lists the agent's conversations; with neither, nothing.
 */
export function useConversationSearch({
  query,
  folderIds,
  agentType,
  enabled,
}: ConversationSearchInput): ConversationSearchOutput {
  const words = query.trim()
  const idle = words === "" && agentType === null
  // Compared by value: a caller may hand over a new array every time.
  const asked = JSON.stringify([words, folderIds, agentType])

  const [answer, setAnswer] = useState<Answer | null>(null)
  // What the server said of its index since that answer.
  const [told, setTold] = useState<ConversationSearchStatus | null>(null)
  const timesTold = useRef(0)

  if (idle && answer) setAnswer(null)

  // The index was still being built then and isn't now: what was missing from
  // the answer can be found. Or the content search was turned off or on.
  const then = answer?.status
  const outdated =
    !!then &&
    !!told &&
    ((then.building && !told.building) || then.enabled !== told.enabled)
  const searching = !idle && (answer?.asked !== asked || outdated)
  const due = enabled && searching

  useEffect(() => {
    if (!due) return
    let over = false
    const timer = setTimeout(() => {
      const [words, folderIds, agentType] = JSON.parse(asked) as [
        string,
        number[] | null,
        AgentType | null,
      ]
      const before = timesTold.current
      searchOnce(words, folderIds, agentType).then(
        (found) => {
          if (over) return
          // What was said meanwhile may be newer than the answer's own.
          if (timesTold.current === before) setTold(null)
          setAnswer({ ...found, asked, failed: false })
        },
        () => {
          if (over) return
          setAnswer({
            hits: NO_HITS,
            more: false,
            status: null,
            asked,
            failed: true,
          })
        }
      )
    }, SEARCH_DEBOUNCE_MS)
    return () => {
      over = true
      clearTimeout(timer)
    }
    // `answer`: one that is outdated as it comes in is asked for again.
  }, [due, asked, answer])

  const listening = words !== ""
  useEffect(() => {
    if (!listening) return
    let disposed = false
    let unlisten: (() => void) | undefined
    const take = (status: ConversationSearchStatus) => {
      if (disposed) return
      timesTold.current += 1
      setTold(status)
    }
    void (async () => {
      const dispose = await subscribe<ConversationSearchStatus>(
        CONVERSATION_SEARCH_STATUS_EVENT,
        take
      )
      if (disposed) dispose()
      else unlisten = dispose
    })()
    const offReconnect = onTransportReconnect(() => {
      // Nothing was heard in between, and a search that failed for the
      // connection can be answered now.
      getConversationSearchStatus().then(take, () => {})
      setAnswer((last) => (last?.failed ? null : last))
    })
    return () => {
      disposed = true
      unlisten?.()
      offReconnect?.()
    }
  }, [listening])

  return {
    hits: answer?.hits ?? NO_HITS,
    more: answer?.more ?? false,
    status: answer?.status ? (told ?? answer.status) : null,
    searching,
    failed: !searching && answer?.failed === true,
  }
}
