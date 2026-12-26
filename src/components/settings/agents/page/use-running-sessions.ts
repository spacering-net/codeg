"use client"

import { useEffect, useState } from "react"

import { acpListConnections } from "@/lib/api"
import type { AgentType } from "@/lib/types"

const EVERY_MS = 15_000

export type RunningSessions = Partial<Record<AgentType, number>>

/** How many conversations each agent runs now. Nothing says when that
 *  changes, so it is asked again while the page is looked at. */
export function useRunningSessions(): RunningSessions {
  const [running, setRunning] = useState<RunningSessions>({})
  useEffect(() => {
    let gone = false
    const read = () => {
      if (document.hidden) return
      acpListConnections().then(
        (connections) => {
          if (gone) return
          const next: RunningSessions = {}
          for (const { agent_type: agentType, status } of connections) {
            if (status === "disconnected" || status === "error") continue
            next[agentType] = (next[agentType] ?? 0) + 1
          }
          setRunning(next)
        },
        // The rows go without the number.
        (err) => console.warn("[Settings] connections not read:", err)
      )
    }
    read()
    const timer = window.setInterval(read, EVERY_MS)
    window.addEventListener("focus", read)
    document.addEventListener("visibilitychange", read)
    return () => {
      gone = true
      window.clearInterval(timer)
      window.removeEventListener("focus", read)
      document.removeEventListener("visibilitychange", read)
    }
  }, [])
  return running
}
