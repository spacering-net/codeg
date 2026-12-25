"use client"

/**
 * The accounts (instances) every agent picker offers, read once and shared:
 * one store, one `listAgentInstances()` and one set of listeners however many
 * pickers are mounted (ref-counted, like `useAcpAgents`). The list stays
 * cached once the last picker unmounts, and the next one to mount reads it
 * again, showing the cached one meanwhile.
 *
 * Read again when the accounts or the agent registry change, when the window
 * gets the focus, and after the transport reconnects.
 */

import { useEffect, useMemo } from "react"
import { create } from "zustand"

import type { InstanceSummary } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { UnsubscribeFn } from "@/lib/transport/types"
import type { AgentType } from "@/lib/types"

import { liveInstancesOfKind } from "./instance-choices"

const REFRESH_EVENTS = [
  "app://acp-agents-updated",
  // `AGENT_INSTANCES_CHANGED_EVENT` of `@/lib/api/agent-instances`.
  "agent-instances-changed",
] as const

interface AgentInstancesStore {
  /** Every account but deleted ones; `null` until first read. */
  instances: InstanceSummary[] | null
}

const useAgentInstancesStore = create<AgentInstancesStore>(() => ({
  instances: null,
}))

// A reply older than one already applied never replaces it.
let latestRequest = 0
let latestApplied = 0

/** Reads the accounts again; a failure keeps the list there is. */
export function refreshAgentInstances(): Promise<void> {
  latestRequest += 1
  const request = latestRequest
  return Promise.resolve()
    .then(() => listAgentInstances())
    .then((list) => {
      if (request <= latestApplied) return
      latestApplied = request
      useAgentInstancesStore.setState({
        instances: list.filter((instance) => !instance.removed_at),
      })
    })
    .catch(() => {})
}

let refCount = 0
let disposers: Array<() => void> = []

function startSharedSubscription(): void {
  const reload = () => {
    if (refCount > 0) void refreshAgentInstances()
  }
  // Never a store write inside the effect that mounts the first picker.
  queueMicrotask(reload)

  if (typeof window !== "undefined") {
    window.addEventListener("focus", reload)
    disposers.push(() => window.removeEventListener("focus", reload))
  }

  for (const event of REFRESH_EVENTS) {
    let unsubscribe: UnsubscribeFn | null = null
    let disposed = false
    try {
      void subscribe<unknown>(event, reload).then(
        (dispose) => {
          if (disposed) dispose()
          else unsubscribe = dispose
        },
        () => {}
      )
    } catch {
      // No transport to subscribe through: focus and mounts still read.
    }
    disposers.push(() => {
      disposed = true
      try {
        unsubscribe?.()
      } catch {
        // Disposing twice, or the transport gone, is harmless.
      }
    })
  }

  try {
    const offReconnect = onTransportReconnect(reload)
    if (offReconnect) disposers.push(offReconnect)
  } catch {
    // No transport yet: nothing to reconnect.
  }
}

function acquireSharedSubscription(): () => void {
  refCount += 1
  if (refCount === 1) startSharedSubscription()
  return () => {
    // Never below zero: a test's reset may have counted this one out.
    refCount = Math.max(0, refCount - 1)
    if (refCount > 0) return
    for (const dispose of disposers) {
      try {
        dispose()
      } catch {
        // Ignore.
      }
    }
    disposers = []
  }
}

export interface UseAgentInstancesResult {
  /** The accounts not deleted — `kind`'s when given (none for `null`),
   *  else every agent's — in their stored order; `null` until read. */
  instances: InstanceSummary[] | null
  refresh: () => Promise<void>
}

export function useAgentInstances(
  kind?: AgentType | null
): UseAgentInstancesResult {
  useEffect(() => acquireSharedSubscription(), [])
  const all = useAgentInstancesStore((state) => state.instances)
  const instances = useMemo(() => {
    if (all === null) return null
    if (kind === undefined) return all
    if (kind === null) return []
    return liveInstancesOfKind(all, kind)
  }, [all, kind])
  return { instances, refresh: refreshAgentInstances }
}

/** Test-only: a cold store, no listeners, no requests counted. */
export function resetAgentInstancesForTest(): void {
  for (const dispose of disposers) dispose()
  disposers = []
  refCount = 0
  latestRequest = 0
  latestApplied = 0
  useAgentInstancesStore.setState({ instances: null })
}
