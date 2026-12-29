"use client"

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"

import { AgentSignInDialog } from "@/components/agents/sign-in"
import { useSourceName } from "@/components/agents/source-picker"
import {
  instanceKind,
  isSettling,
  upsertSnapshot,
  upsertSnapshots,
} from "@/components/agents/readiness-row/readiness-status"
import { useAgentFixDialogs } from "@/components/settings/agents/install"
import {
  AddSourceDialog,
  ChangeKeyDialog,
  type AddStart,
} from "@/components/settings/agents/sources"
import { useAcpAgents } from "@/hooks/use-acp-agents"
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
import type { AgentType } from "@/lib/types"
import { refreshSources } from "@/stores/sources-store"

import { runSetUpAll } from "./set-up-all"

type SettleWaiter = (snapshot: ReadinessSnapshot | undefined) => void

export interface AgentSetup {
  /** `null` until the first list arrives. */
  snapshots: ReadinessSnapshot[] | null
  /** The whole list has arrived, not only changes to single instances. */
  listed: boolean
  /** Why the list couldn't be read (or re-detected). */
  loadError: string | null
  /** Instances with a fix running. */
  busy: ReadonlySet<AgentInstanceId>
  /** Why an instance's last fix failed. */
  errors: Readonly<Record<AgentInstanceId, string>>
  refreshing: boolean
  settingUpAll: boolean
  /**
   * A row's action: sign-in, install and "Choose an installed binary…" open
   * their dialogs, the rest are applied.
   */
  fix: (instance: AgentInstanceId, fix: ReadinessFix) => void
  /** Where the maker of an agent says how to get it, or a newer one, when that
   *  is what it needs and Codeg can do neither; `null` for any other. */
  installGuide: (snapshot: ReadinessSnapshot) => string | null
  /** Stops the running install of the instance's agent. */
  cancelInstall: (instance: AgentInstanceId) => void
  /** "Add connection" for an agent, straight at signing in or at a key. */
  connect: (kind: AgentType, start: AddStart) => void
  /** Asks for another key for a connection whose key is entered in Codeg. */
  changeKey: (instance: AgentInstanceId) => void
  /** Checks one instance again. */
  recheck: (instance: AgentInstanceId) => void
  /** "Re-detect": checks every instance again. */
  refresh: () => Promise<void>
  /** "Set up all" over these instances. */
  setUpAll: (instances: readonly AgentInstanceId[]) => void
  stopSetUpAll: () => void
  /** The sign-in, add, key, install and choose-binary dialogs; render them
   *  once. */
  dialogs: ReactNode
}

interface InstanceTarget {
  instance: AgentInstanceId
  open: boolean
}

interface ConnectTarget {
  kind: AgentType
  start: AddStart
  open: boolean
}

function normalize(list: readonly unknown[]): ReadinessSnapshot[] {
  const out: ReadinessSnapshot[] = []
  for (const value of list) {
    const snapshot = parseReadinessSnapshot(value)
    if (snapshot) out.push(snapshot)
  }
  return out
}

function without(
  record: Readonly<Record<AgentInstanceId, string>>,
  instance: AgentInstanceId
): Record<AgentInstanceId, string> {
  if (!(instance in record)) return record
  const next = { ...record }
  delete next[instance]
  return next
}

/**
 * The data side of the readiness rows, shared by onboarding and the agent
 * guide: the snapshots (kept current by the readiness event), the fixes, the
 * sign-in dialog and "Set up all".
 */
export function useAgentSetup({
  enabled = true,
}: { enabled?: boolean } = {}): AgentSetup {
  const [snapshots, setSnapshots] = useState<ReadinessSnapshot[] | null>(null)
  const [listed, setListed] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [busy, setBusy] = useState<ReadonlySet<AgentInstanceId>>(
    () => new Set()
  )
  const [errors, setErrors] = useState<
    Readonly<Record<AgentInstanceId, string>>
  >({})
  const [refreshing, setRefreshing] = useState(false)
  const [settingUpAll, setSettingUpAll] = useState(false)
  const [signIn, setSignIn] = useState<InstanceTarget | null>(null)
  const [keyOf, setKeyOf] = useState<InstanceTarget | null>(null)
  const [connecting, setConnecting] = useState<ConnectTarget | null>(null)
  const sourceName = useSourceName()
  const { agents } = useAcpAgents()

  // The runner reads the latest snapshots between awaits, so they live in a
  // ref too; `commit` keeps both in step.
  const snapshotsRef = useRef<ReadinessSnapshot[] | null>(null)
  const settleWaiters = useRef(new Map<AgentInstanceId, SettleWaiter[]>())
  const signInDone = useRef<(() => void) | null>(null)
  const aliveRef = useRef(true)
  const runningRef = useRef(false)
  const stopRef = useRef(false)

  const commit = useCallback((next: ReadinessSnapshot[]) => {
    snapshotsRef.current = next
    setSnapshots(next)
    for (const [instance, waiters] of settleWaiters.current) {
      const snapshot = next.find((s) => s.instance === instance)
      if (snapshot && isSettling(snapshot)) continue
      settleWaiters.current.delete(instance)
      for (const resolve of waiters) resolve(snapshot)
    }
  }, [])

  const upsert = useCallback(
    (snapshot: ReadinessSnapshot) => {
      commit(upsertSnapshot(snapshotsRef.current ?? [], snapshot))
    },
    [commit]
  )

  // Install and "Choose an installed binary…" explain themselves in a dialog
  // first; what their requests return lands in the list like any fix's.
  const fixDialogs = useAgentFixDialogs({ onSnapshot: upsert })
  const openFixDialog = fixDialogs.handle

  /** Lets a waiting "Set up all" go on (it then sees it was stopped). */
  const releaseAll = useCallback(() => {
    const waiting = settleWaiters.current
    settleWaiters.current = new Map()
    for (const [instance, waiters] of waiting) {
      const snapshot = snapshotsRef.current?.find(
        (s) => s.instance === instance
      )
      for (const resolve of waiters) resolve(snapshot)
    }
    const done = signInDone.current
    signInDone.current = null
    done?.()
  }, [])

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
      stopRef.current = true
      releaseAll()
    }
  }, [releaseAll])

  useEffect(() => {
    if (!enabled) return
    let cancelled = false
    // What changed while the list was on its way wins over it.
    let changed: ReadinessSnapshot[] = []
    let latest = 0
    const load = () => {
      const request = ++latest
      changed = []
      listAgentReadiness()
        .then((list) => {
          if (cancelled || request !== latest) return
          setLoadError(null)
          commit(upsertSnapshots(normalize(list), changed))
          setListed(true)
        })
        .catch((err: unknown) => {
          if (cancelled || request !== latest) return
          setLoadError(toErrorMessage(err))
        })
    }
    load()
    // Listed again once events arrive: what changed before that was missed.
    const unsubscribe = subscribeAgentReadiness((value) => {
      if (cancelled) return
      const snapshot = parseReadinessSnapshot(value)
      if (!snapshot) return
      changed = upsertSnapshot(changed, snapshot)
      upsert(snapshot)
    }, load)
    // Whatever changed while the connection was gone was missed too: an
    // install that ended meanwhile, which "Set up all" may be waiting for.
    const offReconnect = onTransportReconnect(load)
    return () => {
      cancelled = true
      offReconnect?.()
      unsubscribe()
    }
  }, [enabled, commit, upsert])

  const refreshOne = useCallback(
    async (instance: AgentInstanceId) => {
      try {
        const list = await refreshAgentReadiness(instance)
        if (!aliveRef.current) return
        for (const snapshot of normalize(list)) upsert(snapshot)
      } catch (err) {
        console.error("[AgentSetup] re-detect failed:", err)
      }
    },
    [upsert]
  )

  const refresh = useCallback(async () => {
    setRefreshing(true)
    try {
      const list = await refreshAgentReadiness()
      if (!aliveRef.current) return
      setLoadError(null)
      commit(normalize(list))
    } catch (err) {
      if (aliveRef.current) setLoadError(toErrorMessage(err))
    } finally {
      if (aliveRef.current) setRefreshing(false)
    }
  }, [commit])

  const whileBusy = useCallback(
    async (instance: AgentInstanceId, work: () => Promise<void>) => {
      setBusy((prev) => new Set(prev).add(instance))
      await work()
      if (!aliveRef.current) return
      setBusy((prev) => {
        const next = new Set(prev)
        next.delete(instance)
        return next
      })
    },
    []
  )

  const apply = useCallback(
    (instance: AgentInstanceId, fix: ReadinessFix) => {
      setErrors((prev) => without(prev, instance))
      return whileBusy(instance, async () => {
        try {
          const next = parseReadinessSnapshot(
            await applyReadinessFix(instance, fix)
          )
          if (next && aliveRef.current) upsert(next)
        } catch (err) {
          if (!aliveRef.current) return
          setErrors((prev) => ({ ...prev, [instance]: toErrorMessage(err) }))
        }
      })
    },
    [upsert, whileBusy]
  )

  const recheck = useCallback(
    (instance: AgentInstanceId) =>
      void whileBusy(instance, () => refreshOne(instance)),
    [refreshOne, whileBusy]
  )

  const connect = useCallback(
    (kind: AgentType, start: AddStart) =>
      setConnecting({ kind, start, open: true }),
    []
  )

  const changeKey = useCallback(
    (instance: AgentInstanceId) => setKeyOf({ instance, open: true }),
    []
  )

  const openSignIn = useCallback(
    (instance: AgentInstanceId) =>
      new Promise<void>((resolve) => {
        signInDone.current?.()
        signInDone.current = resolve
        setSignIn({ instance, open: true })
      }),
    []
  )

  const onSignInOpenChange = useCallback(
    (open: boolean) => {
      if (open || !signIn) return
      const instance = signIn.instance
      // Kept mounted, closed, so the dialog can animate out.
      setSignIn({ instance, open: false })
      const done = signInDone.current
      signInDone.current = null
      void refreshOne(instance).finally(() => done?.())
    },
    [signIn, refreshOne]
  )

  const waitSettled = useCallback((instance: AgentInstanceId) => {
    const now = snapshotsRef.current?.find((s) => s.instance === instance)
    if (!now || !isSettling(now) || stopRef.current) {
      return Promise.resolve(now)
    }
    return new Promise<ReadinessSnapshot | undefined>((resolve) => {
      const waiters = settleWaiters.current.get(instance) ?? []
      waiters.push(resolve)
      settleWaiters.current.set(instance, waiters)
    })
  }, [])

  const agentOf = useCallback(
    (instance: AgentInstanceId) =>
      agents.find(({ agent_type }) => agent_type === instanceKind(instance)),
    [agents]
  )

  const installGuide = useCallback(
    ({ instance, fix }: ReadinessSnapshot) => {
      if (fix !== "install" && fix !== "update_mine") return null
      const agent = agentOf(instance)
      return (
        (agent?.distribution_type === "system" && agent.install_url) || null
      )
    },
    [agentOf]
  )

  const fix = useCallback(
    (instance: AgentInstanceId, which: ReadinessFix) => {
      if (which === "sign_in") {
        void openSignIn(instance)
        return
      }
      // There is no plan of such an install to show first.
      const isPlain =
        which === "install" && agentOf(instance)?.distribution_type === "uvx"
      if (!isPlain && openFixDialog(instance, which)) {
        // The dialog shows how this one goes; an older error is stale.
        setErrors((prev) => without(prev, instance))
        return
      }
      void apply(instance, which)
    },
    [agentOf, apply, openSignIn, openFixDialog]
  )

  // The events say how it ends; the answer may be older than the last one.
  const cancelInstall = useCallback((instance: AgentInstanceId) => {
    setErrors((prev) => without(prev, instance))
    cancelAgentInstall(instance).catch((err: unknown) => {
      if (!aliveRef.current) return
      setErrors((prev) => ({ ...prev, [instance]: toErrorMessage(err) }))
    })
  }, [])

  const setUpAll = useCallback(
    (instances: readonly AgentInstanceId[]) => {
      if (runningRef.current) return
      runningRef.current = true
      stopRef.current = false
      setSettingUpAll(true)
      void runSetUpAll(instances, {
        current: (instance) =>
          snapshotsRef.current?.find((s) => s.instance === instance),
        settled: waitSettled,
        apply,
        signIn: openSignIn,
        stopped: () => stopRef.current,
      }).finally(() => {
        runningRef.current = false
        if (aliveRef.current) setSettingUpAll(false)
      })
    },
    [apply, openSignIn, waitSettled]
  )

  const stopSetUpAll = useCallback(() => {
    stopRef.current = true
    releaseAll()
  }, [releaseAll])

  const dialogs = (
    <>
      {signIn && (
        <AgentSignInDialog
          instance={signIn.instance}
          name={
            instanceKind(signIn.instance) === signIn.instance
              ? undefined
              : sourceName(signIn.instance)
          }
          open={signIn.open}
          onOpenChange={onSignInOpenChange}
        />
      )}
      {connecting && (
        <AddSourceDialog
          kind={connecting.kind}
          start={connecting.start}
          open={connecting.open}
          onOpenChange={(open) => {
            // Kept mounted, closed, so the dialog can animate out.
            if (!open) setConnecting({ ...connecting, open: false })
          }}
          onAdded={() => void refreshOne(connecting.kind)}
        />
      )}
      {keyOf && (
        <ChangeKeyDialog
          id={keyOf.instance}
          open={keyOf.open}
          onOpenChange={(open) => setKeyOf({ ...keyOf, open })}
          onSaved={() => {
            const { instance } = keyOf
            void whileBusy(instance, () => refreshOne(instance)).then(() =>
              refreshSources(instanceKind(instance))
            )
          }}
        />
      )}
      {fixDialogs.dialogs}
    </>
  )

  return {
    snapshots,
    listed,
    loadError,
    busy,
    errors,
    refreshing,
    settingUpAll,
    fix,
    installGuide,
    cancelInstall,
    connect,
    changeKey,
    recheck,
    refresh,
    setUpAll,
    stopSetUpAll,
    dialogs,
  }
}
