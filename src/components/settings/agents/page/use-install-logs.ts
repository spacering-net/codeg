"use client"

import { useCallback, useEffect, useRef, useState } from "react"

import { subscribe } from "@/lib/platform"
import type { AgentInstallEvent, AgentType } from "@/lib/types"

const AGENT_INSTALL_EVENT = "app://agent-install"

/** What the backend does by itself says which agent it is for in its id
 *  (`task_id` in `readiness/production.rs`). */
const BACKEND_TASK = /^readiness-install\/(.+)\/[^/]+$/

export interface InstallLogs {
  /** What the last install, upgrade or removal of each agent printed. */
  logs: Partial<Record<AgentType, readonly string[]>>
  /** What `taskId` prints is `agentType`'s. Resolves once none of it can be
   *  missed. */
  follow: (taskId: string, agentType: AgentType) => Promise<void>
}

/** What is printed while agents' packages are changed, by this page or by the
 *  backend. It stays until the next one of the same agent. */
export function useInstallLogs(): InstallLogs {
  const [logs, setLogs] = useState<InstallLogs["logs"]>({})
  const agentOf = useRef(new Map<string, AgentType>())
  const listening = useRef<Promise<void>>(Promise.resolve())

  useEffect(() => {
    const subscribed = subscribe<AgentInstallEvent>(
      AGENT_INSTALL_EVENT,
      ({ task_id: taskId, kind, payload }) => {
        const agentType =
          agentOf.current.get(taskId) ??
          (BACKEND_TASK.exec(taskId)?.[1] as AgentType | undefined)
        if (!agentType) return
        const line = kind === "failed" ? `ERROR: ${payload}` : payload
        setLogs((prev) => ({
          ...prev,
          [agentType]:
            kind === "started" ? [] : [...(prev[agentType] ?? []), line],
        }))
      }
    )
    listening.current = subscribed.then(
      () => {},
      (err) => console.warn("[Settings] install log failed:", err)
    )
    return () => {
      subscribed.then(
        (unsubscribe) => unsubscribe(),
        () => {}
      )
    }
  }, [])

  const follow = useCallback((taskId: string, agentType: AgentType) => {
    agentOf.current.set(taskId, agentType)
    return listening.current
  }, [])

  return { logs, follow }
}
