"use client"

import { useCallback, useMemo, useSyncExternalStore } from "react"

import {
  getLastAdvertisedCommands,
  subscribeLastAdvertisedCommands,
} from "@/lib/advertised-commands-store"
import type { AgentType, AvailableCommandInfo } from "@/lib/types"

/** The commands an agent without a session is known by: those it last had in
 *  the folder, by name. `null`: none are known, or no agent is asked about. */
export function useKnownCommands(
  agentType: AgentType | null,
  folder: string | null | undefined
): AvailableCommandInfo[] | null {
  const read = useCallback(
    () => (agentType ? getLastAdvertisedCommands(agentType, folder) : null),
    [agentType, folder]
  )
  const known = useSyncExternalStore(
    subscribeLastAdvertisedCommands,
    read,
    read
  )
  return useMemo(
    () => known && known.map(({ name }) => ({ name, description: "" })),
    [known]
  )
}
