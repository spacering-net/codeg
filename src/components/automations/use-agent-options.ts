"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { describeAgentOptions } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"
import type { AgentOptionsSnapshot, AgentType } from "@/lib/types"

// Module-scope probe cache, isolated from the chat selectors (same approach as
// delegation-agent-defaults). The TTL absorbs rapid re-opens, and the size
// limit bounds snapshots for folders and models that are never revisited.
// The inflight map lets the editor and its config section share a probe.
const CACHE_TTL_MS = 30_000
const MAX_CACHED_SNAPSHOTS = 32

interface CachedSnapshot {
  snapshot: AgentOptionsSnapshot
  ts: number
}

// Keyed by (agent, source, whose session, folderPath, applied values): two
// sources of an agent can offer different models, without a named one the rules
// can pick another for a user's new session than for background work, the same
// agent probed in two target folders can
// surface different folder/project-scoped slash commands or options, so a
// folder switch must not return another folder's cached snapshot — and an agent
// that derives one option's choices from another's value (opencode lists
// `effort` per model, goose `model` per provider) answers differently per value
// applied.
// JSON.stringify is a collision-free composite key (and avoids a literal NUL
// separator).
const snapshotCache = new Map<string, CachedSnapshot>()
const inflight = new Map<string, Promise<AgentOptionsSnapshot>>()

function rememberSnapshot(key: string, entry: CachedSnapshot): void {
  snapshotCache.delete(key)
  snapshotCache.set(key, entry)
  if (snapshotCache.size > MAX_CACHED_SNAPSHOTS) {
    const oldest = snapshotCache.keys().next()
    if (!oldest.done) snapshotCache.delete(oldest.value)
  }
}

/** The values a probe applies, in one canonical spelling: sorted by id, so
 *  the same values key one probe whichever order a host built them in. `null`
 *  for none. */
function appliedKey(applied: Record<string, string> | null): string | null {
  if (!applied) return null
  const entries = Object.entries(applied).sort(([a], [b]) =>
    a < b ? -1 : a > b ? 1 : 0
  )
  return entries.length > 0 ? JSON.stringify(entries) : null
}

function cacheKey(
  agent: AgentType,
  source: AgentInstanceId | null,
  newSession: boolean,
  folderPath: string | null,
  applied: string | null
): string {
  return JSON.stringify([
    agent,
    source,
    newSession,
    folderPath ?? null,
    applied,
  ])
}

function readCache(
  agent: AgentType,
  source: AgentInstanceId | null,
  newSession: boolean,
  folderPath: string | null,
  applied: string | null
): AgentOptionsSnapshot | null {
  const key = cacheKey(agent, source, newSession, folderPath, applied)
  const entry = snapshotCache.get(key)
  if (!entry) return null
  if (Date.now() - entry.ts > CACHE_TTL_MS) {
    snapshotCache.delete(key)
    return null
  }
  rememberSnapshot(key, entry)
  return entry.snapshot
}

function fetchOptions(
  agent: AgentType,
  source: AgentInstanceId | null,
  newSession: boolean,
  folderPath: string | null,
  applied: string | null
): Promise<AgentOptionsSnapshot> {
  const key = cacheKey(agent, source, newSession, folderPath, applied)
  let promise = inflight.get(key)
  if (!promise) {
    const values = applied
      ? (Object.fromEntries(JSON.parse(applied)) as Record<string, string>)
      : null
    promise = describeAgentOptions(
      agent,
      folderPath,
      values,
      source,
      newSession
    )
      .then((snapshot) => {
        rememberSnapshot(key, { snapshot, ts: Date.now() })
        inflight.delete(key)
        return snapshot
      })
      .catch((err) => {
        inflight.delete(key)
        throw err
      })
    inflight.set(key, promise)
  }
  return promise
}

/** Test-only: forget every cached and in-flight probe, so a test cannot be
 *  served another test's snapshot. */
export function __resetAgentOptionsCacheForTests(): void {
  snapshotCache.clear()
  inflight.clear()
}

export interface AgentOptionsState {
  snapshot: AgentOptionsSnapshot | null
  /** Which agent `snapshot` was probed from — NOT necessarily the `agentType`
   *  argument. The two diverge for the whole debounce window after an agent
   *  switch (the previous snapshot stays on screen until the re-probe lands),
   *  so anything that interprets the snapshot's CONTENT — localising the
   *  agent's own vocabulary, say — has to key on this rather than on the
   *  currently-selected agent. Null whenever `snapshot` is. */
  snapshotAgentType: AgentType | null
  /** The source the shown snapshot was probed on, as requested; `null`: the
   *  one the agent's rules pick. */
  snapshotSource: AgentInstanceId | null
  /** The model the shown snapshot was probed FOR — the request's own key, not
   *  the agent's answer (`null` when probed without one). Diverges from the
   *  host's selection for the same debounce window as `snapshotAgentType`. */
  snapshotModel: string | null
  /** Every value the shown snapshot was probed for (`model` and the
   *  `alsoApply` ids), as requested; `null` when probed without any. */
  snapshotConfig: Readonly<Record<string, string>> | null
  /** Whether the shown snapshot was probed for the current (agent, source,
   *  folder, model). When false, its options belong to a previous selection and must
   *  not be offered for picking: a value chosen off them would land in the new
   *  selection. */
  current: boolean
  loading: boolean
  error: string | null
  reload: () => void
  /** Resolve the snapshot for a save-time read, keyed to the CURRENT agent +
   *  folder (never a snapshot retained across an agent/folder switch): the cached
   *  one if fresh, else the in-flight/fresh probe, bounded so a wedged probe never
   *  blocks saving (returns null on timeout/failure → caller falls back to raw
   *  overrides). */
  ensure: () => Promise<AgentOptionsSnapshot | null>
}

/**
 * Probe (`describeAgentOptions`) the agent's modes / config options / slash
 * commands via a transient session, with a shared module cache. One probe feeds
 * both the automation editor's config selectors and its `/` command menu — the
 * config snapshot now carries `available_commands` (captured in the same probe).
 */
export function useAgentOptions(
  agentType: AgentType,
  folderPath: string | null = null,
  /** When false, the automatic probe is suppressed (no transient CLI spawn) —
   *  for editors whose agent-override section is collapsed. `ensure()` still
   *  probes on demand at save time. */
  enabled: boolean = true,
  /** The host's current config selections — only `model` (and the
   *  `alsoApply` ids) is consumed: the probe applies it before snapshotting so
   *  agent-derived option lists (opencode's per-model `effort`) match the
   *  selection. Changing it re-probes; the snapshot cache is keyed by it. */
  preferredConfigValues?: Record<string, string> | null,
  /** Further ids of `preferredConfigValues` to apply alongside `model`: the
   *  options the model list itself hangs off (goose's `provider`, #1504). */
  alsoApply: readonly string[] = [],
  /** The source fixed for the agent: its models are the ones to offer. */
  source: AgentInstanceId | null = null,
  /** Without a fixed source: whether the user starts the session, or it is
   *  work nobody watches. The rules can pick another one for each. */
  newSession: boolean = false
): AgentOptionsState {
  const applied = appliedKey(
    preferredConfigValues
      ? Object.fromEntries(
          [MODEL_CONFIG_OPTION_ID, ...alsoApply].flatMap((id) => {
            const value = preferredConfigValues[id]
            return value ? [[id, value]] : []
          })
        )
      : null
  )
  // Snapshot and its provenance live in ONE state value so they can never be
  // rendered out of step — see `snapshotAgentType`.
  const [loaded, setLoaded] = useState<{
    agent: AgentType
    source: AgentInstanceId | null
    folder: string | null
    applied: string | null
    snapshot: AgentOptionsSnapshot
  } | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const reqRef = useRef(0)

  const load = useCallback(
    (
      agent: AgentType,
      source: AgentInstanceId | null,
      folder: string | null,
      applied: string | null,
      force: boolean
    ) => {
      // Bump FIRST so a cache hit also invalidates any still-in-flight probe for a
      // previously-selected (agent, folder, model) — otherwise that slow probe's
      // late result would overwrite the snapshot for the now-current one.
      const id = ++reqRef.current
      const key = cacheKey(agent, source, newSession, folder, applied)
      if (force) {
        snapshotCache.delete(key)
        inflight.delete(key)
      } else {
        const cached = readCache(agent, source, newSession, folder, applied)
        if (cached) {
          setLoaded({ agent, source, folder, applied, snapshot: cached })
          setError(null)
          setLoading(false)
          return
        }
      }
      setLoading(true)
      setError(null)
      setLoaded(null)
      fetchOptions(agent, source, newSession, folder, applied)
        .then((fresh) => {
          if (reqRef.current !== id) return
          setLoaded({ agent, source, folder, applied, snapshot: fresh })
          setLoading(false)
        })
        .catch((e) => {
          if (reqRef.current !== id) return
          setError(toErrorMessage(e))
          setLoading(false)
        })
    },
    [newSession]
  )

  useEffect(() => {
    if (!enabled) return
    // Debounce so switching agents/folders/models quickly doesn't fire a probe
    // (CLI spawn) per click; the last (agent, folder, model) landed on wins.
    const handle = window.setTimeout(() => {
      void load(agentType, source, folderPath, applied, false)
    }, 250)
    return () => window.clearTimeout(handle)
  }, [agentType, source, folderPath, applied, load, enabled])

  const reload = useCallback(
    () => load(agentType, source, folderPath, applied, true),
    [agentType, source, folderPath, applied, load]
  )

  const ensure = useCallback(async (): Promise<AgentOptionsSnapshot | null> => {
    // Resolve against the CURRENT (agent, folder, model), not the retained
    // React `snapshot`: after an agent/folder/model switch the previous snapshot
    // lingers until the debounced re-probe lands, and returning it here would
    // pin the wrong agent's/folder's/model's defaults into the save. The module
    // cache + inflight map are keyed by (agent, folder, model), so a hit is
    // instant and a switch rides the effect's in-flight probe (no double spawn).
    const cached = readCache(agentType, source, newSession, folderPath, applied)
    if (cached) return cached
    // Bound the wait so a wedged probe degrades to "save with raw overrides"
    // rather than hanging the save.
    let timer: number | undefined
    const timeout = new Promise<null>((resolve) => {
      timer = window.setTimeout(() => resolve(null), 5000)
    })
    try {
      return await Promise.race([
        fetchOptions(agentType, source, newSession, folderPath, applied).catch(
          () => null
        ),
        timeout,
      ])
    } finally {
      if (timer !== undefined) window.clearTimeout(timer)
    }
  }, [agentType, source, newSession, folderPath, applied])

  const loadedApplied = loaded?.applied ?? null
  const snapshotConfig = useMemo(
    () =>
      loadedApplied
        ? (Object.fromEntries(JSON.parse(loadedApplied)) as Record<
            string,
            string
          >)
        : null,
    [loadedApplied]
  )

  return {
    snapshot: loaded?.snapshot ?? null,
    snapshotAgentType: loaded?.agent ?? null,
    snapshotSource: loaded?.source ?? null,
    snapshotModel: snapshotConfig?.[MODEL_CONFIG_OPTION_ID] ?? null,
    snapshotConfig,
    current:
      loaded !== null &&
      loaded.agent === agentType &&
      loaded.source === source &&
      loaded.folder === (folderPath ?? null) &&
      loaded.applied === applied,
    loading,
    error,
    reload,
    ensure,
  }
}
