"use client"

/**
 * The questions a conversation asked with Codeg's own tool that wait for the
 * user, as the backend keeps them. A connection has them among its open
 * requests; these are what there is to show while the conversation has none.
 */

import { useEffect, useState } from "react"

import type { AgentRequest } from "@/lib/agent-contract"
import { listPendingQuestions } from "@/lib/api/transcript"
import { COLLAB_CHANGED_EVENT, type CollabChanged } from "@/lib/collab"
import { isKeptQuestion } from "@/lib/kept-questions"
import { onTransportReconnect, subscribe } from "@/lib/platform"

const NONE: AgentRequest[] = []

/** What reads the questions of each conversation that is shown. */
const readers = new Set<() => void>()

/** One was answered, maybe after somebody else had: read them again. */
export function readKeptQuestions(): void {
  for (const read of readers) read()
}

const idsOf = (requests: readonly AgentRequest[]): string =>
  requests.map((request) => request.request_id).join(" ")

/**
 * `shown`: the open requests of the conversation's connection. When a question
 * leaves those, it was settled or its connection went: `null` until the backend
 * has been asked which.
 */
export function useKeptQuestions(
  conversationId: number | null,
  shown: readonly AgentRequest[]
): AgentRequest[] | null {
  const since = `${conversationId}: ${idsOf(shown.filter(isKeptQuestion))}`
  const [found, setFound] = useState({ since: "", requests: NONE })

  useEffect(() => {
    if (conversationId === null) return
    let over = false
    let latest = 0
    const read = async () => {
      const own = ++latest
      try {
        const requests = await listPendingQuestions(conversationId)
        if (over || own !== latest) return
        setFound((held) =>
          held.since === since && idsOf(held.requests) === idsOf(requests)
            ? held
            : { since, requests }
        )
      } catch (error) {
        console.warn("[ask] the open questions could not be read:", error)
      }
    }
    const reread = () => void read()
    readers.add(reread)
    void read()

    const off: Array<() => void> = []
    const listen = async () => {
      const stop = await subscribe<CollabChanged>(
        COLLAB_CHANGED_EVENT,
        ({ root_id }) => {
          if (root_id === conversationId) void read()
        }
      )
      if (over) {
        stop()
        return
      }
      off.push(stop)
      const stopReconnect = onTransportReconnect(reread)
      if (stopReconnect) off.push(stopReconnect)
    }
    listen().catch((error: unknown) => {
      console.warn("[ask] changes to the questions are not heard:", error)
    })
    return () => {
      over = true
      readers.delete(reread)
      for (const stop of off) stop()
    }
  }, [conversationId, since])

  return found.since === since ? found.requests : null
}
