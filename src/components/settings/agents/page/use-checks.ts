"use client"

import { useCallback, useState } from "react"

import {
  acpDetectAgentLocalVersion,
  acpGetAgentStatus,
  acpPreflight,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AcpAgentInfo, AgentType } from "@/lib/types"

import type { AgentCheckState } from "./checks"

export interface AgentChecks {
  /** What the last run of each agent found. */
  results: Partial<Record<AgentType, AgentCheckState>>
  /** The agents being checked now. */
  running: Partial<Record<AgentType, boolean>>
  /** Runs them; `fresh`: without what the backend remembers. */
  run: (agentType: AgentType, fresh?: boolean) => Promise<void>
}

/** What an agent needs on this computer, looked at when its page asks. What
 *  is found of its version goes to the page's list. */
export function useAgentChecks(
  update: (agentType: AgentType, known: Partial<AcpAgentInfo>) => void
): AgentChecks {
  const [results, setResults] = useState<AgentChecks["results"]>({})
  const [running, setRunning] = useState<AgentChecks["running"]>({})
  const run = useCallback(
    async (agentType: AgentType, fresh?: boolean) => {
      setRunning((held) => ({ ...held, [agentType]: true }))
      const [checks, version, status] = await Promise.allSettled([
        acpPreflight(agentType, fresh),
        acpDetectAgentLocalVersion(agentType),
        acpGetAgentStatus(agentType),
      ])
      const known: Partial<AcpAgentInfo> = {}
      if (version.status === "fulfilled" && version.value !== null) {
        known.installed_version = version.value
      }
      // An install of what it runs on makes it available.
      if (status.status === "fulfilled") {
        known.available = status.value.available
      }
      update(agentType, known)
      setResults((held) => ({
        ...held,
        [agentType]:
          checks.status === "fulfilled"
            ? { result: checks.value }
            : { error: toErrorMessage(checks.reason) },
      }))
      setRunning((held) => ({ ...held, [agentType]: false }))
    },
    [update]
  )
  return { results, running, run }
}
