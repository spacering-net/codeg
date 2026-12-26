"use client"

import { createContext, useContext } from "react"

/**
 * The launch calls of the connection's background sub-agents still running —
 * the item ids of the calls behind its outstanding `agent` tasks
 * (`BackgroundActivity`, the producer's own word) — provided once by
 * `MessageListView` and read by the Agent card.
 *
 * A launch card re-read from disk carries a pending lifecycle marker, which on
 * its own reads "launched · result pending": a transcript cannot tell a child
 * still at work from one whose CLI died. The outstanding set can, so a card it
 * names is drawn running instead.
 */
const RunningBackgroundAgentsContext = createContext<ReadonlySet<string>>(
  new Set()
)

export const RunningBackgroundAgentsProvider =
  RunningBackgroundAgentsContext.Provider

export function useRunningBackgroundAgents(): ReadonlySet<string> {
  return useContext(RunningBackgroundAgentsContext)
}
