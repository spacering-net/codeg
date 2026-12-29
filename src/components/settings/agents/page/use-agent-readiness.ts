"use client"

import { useCallback, useEffect, useState } from "react"

import {
  upsertSnapshot,
  upsertSnapshots,
} from "@/components/agents/readiness-row"
import {
  parseReadinessSnapshot,
  type AgentInstanceId,
  type ReadinessFix,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  applyReadinessFix,
  cancelAgentInstall,
  listAgentReadiness,
  refreshAgentReadiness,
  subscribeAgentReadiness,
} from "@/lib/api/agent-readiness"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect } from "@/lib/platform"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

/** What this window knew last. Whoever looks next starts from it: without,
 *  every agent would read "checking" until the same list has come again. */
let known: ReadinessSnapshot[] = []
registerBackendScopedStoreReset(() => {
  known = []
})

/** The snapshots with their open tags normalized; anything else dropped. */
function normalize(list: readonly unknown[]): ReadinessSnapshot[] {
  const out: ReadinessSnapshot[] = []
  for (const value of list) {
    const snapshot = parseReadinessSnapshot(value)
    if (snapshot) out.push(snapshot)
  }
  return out
}

export interface AgentReadinessState {
  /** Every instance's latest snapshot; until `loaded`, the last known. */
  snapshots: ReadinessSnapshot[]
  /** The first list came back (or failed): an instance without a snapshot
   *  now has none, rather than one still on its way. */
  loaded: boolean
  /** The fix that is running, of the instances that have one. */
  busy: Partial<Record<AgentInstanceId, ReadinessFix>>
  /** Instances being detected again. */
  refreshing: Partial<Record<AgentInstanceId, boolean>>
  /** Why an instance's last fix or refresh failed. */
  errors: Partial<Record<AgentInstanceId, string>>
  /** Detects again: one instance, or all of them. */
  refresh: (instance?: AgentInstanceId) => Promise<void>
  /** Runs a fix the backend carries out itself. */
  apply: (instance: AgentInstanceId, fix: ReadinessFix) => Promise<void>
  /** Stops the running install of the instance's agent. */
  cancelInstall: (instance: AgentInstanceId) => void
  /** Takes a snapshot another request returned (an install started in its
   *  dialog, a binary chosen in its own). */
  receive: (snapshot: ReadinessSnapshot) => void
}

/**
 * The agents' readiness for the settings page: the list once, then every
 * change the backend pushes. Readiness never blocks the page: a call that
 * fails leaves the rows without a snapshot (or with the last one) and the
 * error on the instance.
 */
export function useAgentReadiness(): AgentReadinessState {
  const [snapshots, setSnapshots] = useState(known)
  const [loaded, setLoaded] = useState(false)
  const [busy, setBusy] = useState<AgentReadinessState["busy"]>({})
  const [refreshing, setRefreshing] = useState<
    Partial<Record<AgentInstanceId, boolean>>
  >({})
  const [errors, setErrors] = useState<
    Partial<Record<AgentInstanceId, string>>
  >({})

  useEffect(() => {
    let active = true
    let unsubscribe: (() => void) | undefined
    // What changed while the list was on its way wins over it.
    let changed: ReadinessSnapshot[] = []
    let latest = 0
    // Through a promise even when the call throws: the list arrives (or
    // fails) after the effect, never inside it.
    const load = () => {
      const request = ++latest
      changed = []
      Promise.resolve()
        .then(() => listAgentReadiness())
        .then((list) => {
          if (!active || request !== latest) return
          setSnapshots(upsertSnapshots(normalize(list), changed))
          setLoaded(true)
        })
        .catch((err) => {
          console.warn("[Settings] readiness list failed:", err)
          if (active && request === latest) setLoaded(true)
        })
    }
    load()
    // Listed again once events arrive: what changed before that was missed.
    try {
      unsubscribe = subscribeAgentReadiness((value) => {
        const snapshot = parseReadinessSnapshot(value)
        if (active && snapshot) {
          changed = upsertSnapshot(changed, snapshot)
          setSnapshots((prev) => upsertSnapshot(prev, snapshot))
        }
      }, load)
    } catch (err) {
      console.warn("[Settings] readiness subscription failed:", err)
    }
    // Whatever changed while the connection was gone was missed too.
    const offReconnect = onTransportReconnect(load)
    return () => {
      active = false
      offReconnect?.()
      if (typeof unsubscribe === "function") unsubscribe()
    }
  }, [])

  useEffect(() => {
    if (loaded) known = snapshots
  }, [loaded, snapshots])

  const setInstanceError = useCallback(
    (instance: AgentInstanceId, message: string | null) => {
      setErrors((prev) => {
        if (message === null) {
          if (!(instance in prev)) return prev
          const next = { ...prev }
          delete next[instance]
          return next
        }
        return { ...prev, [instance]: message }
      })
    },
    []
  )

  const refresh = useCallback(
    async (instance?: AgentInstanceId) => {
      if (instance) setRefreshing((prev) => ({ ...prev, [instance]: true }))
      try {
        const list = normalize(await refreshAgentReadiness(instance))
        setSnapshots((prev) => (instance ? upsertSnapshots(prev, list) : list))
        setLoaded(true)
        if (instance) setInstanceError(instance, null)
      } catch (err) {
        if (instance) setInstanceError(instance, toErrorMessage(err))
        else console.warn("[Settings] readiness refresh failed:", err)
      } finally {
        if (instance) setRefreshing((prev) => ({ ...prev, [instance]: false }))
      }
    },
    [setInstanceError]
  )

  const apply = useCallback(
    async (instance: AgentInstanceId, fix: ReadinessFix) => {
      setBusy((prev) => ({ ...prev, [instance]: fix }))
      setInstanceError(instance, null)
      try {
        const snapshot = parseReadinessSnapshot(
          await applyReadinessFix(instance, fix)
        )
        if (snapshot) setSnapshots((prev) => upsertSnapshot(prev, snapshot))
      } catch (err) {
        setInstanceError(instance, toErrorMessage(err))
      } finally {
        setBusy((prev) => ({ ...prev, [instance]: undefined }))
      }
    },
    [setInstanceError]
  )

  // The events say how it ends; the answer may be older than the last one.
  const cancelInstall = useCallback(
    (instance: AgentInstanceId) => {
      setInstanceError(instance, null)
      cancelAgentInstall(instance).catch((err: unknown) => {
        setInstanceError(instance, toErrorMessage(err))
      })
    },
    [setInstanceError]
  )

  const receive = useCallback((snapshot: ReadinessSnapshot) => {
    setSnapshots((prev) => upsertSnapshot(prev, snapshot))
  }, [])

  return {
    snapshots,
    loaded,
    busy,
    refreshing,
    errors,
    refresh,
    apply,
    cancelInstall,
    receive,
  }
}
