"use client"

import { useEffect, useMemo, useState } from "react"
import type { Transport } from "@/lib/transport"
import { resolvePluginText } from "./localization"
import { useHostPlugins } from "./store"
import {
  MAX_PLUGIN_WORKSPACE_ROW_BADGES,
  MAX_WORKSPACE_ROW_BADGE_INPUT_BYTES,
  MAX_WORKSPACE_ROW_BADGE_LABEL_CHARS,
  WORKSPACE_ROW_BADGE_BATCH_SIZE,
  WORKSPACE_ROW_BADGE_DEBOUNCE_MS,
  WORKSPACE_ROW_BADGE_MAX_CONCURRENCY,
  WORKSPACE_ROW_BADGE_TONES,
  type InstalledPlugin,
  type ParsedWorkspaceRowBadgeEntry,
  type PluginWorkspaceRowBadgeTone,
  type ResolvedPluginWorkspaceRowBadgeDeclaration,
  type ResolvedWorkspaceRowBadge,
  type WorkspaceRowBadgeFolderLike,
  type WorkspaceRowBadgeInput,
  type WorkspaceRowBadgeInputItem,
} from "./types"

const utf8Encoder = new TextEncoder()

function utf8ByteLength(value: string): number {
  return utf8Encoder.encode(value).byteLength
}

export function pluginWorkspaceRowBadgeKey(pluginId: string, badgeId: string) {
  return `${pluginId}:${badgeId}`
}

const WORKSPACE_ROW_BADGE_TONE_SET = new Set<string>(WORKSPACE_ROW_BADGE_TONES)

// Rejects C0/C1 control characters (including \t, \n, \r, \0, ESC, DEL),
// Unicode line/paragraph separators, zero-width space, bidi overrides/isolates,
// and BOM.
const WORKSPACE_ROW_BADGE_FORBIDDEN_CHARS_RE =
  /[\p{Cc}\u200B\u2028\u2029\u202A-\u202E\u2066-\u2069\uFEFF]/u

export function sanitizeWorkspaceRowBadgeLabel(raw: unknown): string | null {
  if (typeof raw !== "string" || raw.length === 0) return null
  if (raw !== raw.trim()) return null
  if (WORKSPACE_ROW_BADGE_FORBIDDEN_CHARS_RE.test(raw)) return null
  if (Array.from(raw).length > MAX_WORKSPACE_ROW_BADGE_LABEL_CHARS) return null
  return raw
}

export function parseWorkspaceRowBadgeTone(
  raw: unknown
): PluginWorkspaceRowBadgeTone | null {
  if (raw === undefined) return "muted"
  if (typeof raw === "string" && WORKSPACE_ROW_BADGE_TONE_SET.has(raw)) {
    return raw as PluginWorkspaceRowBadgeTone
  }
  return null
}

export function parseWorkspaceRowBadgeResults(
  raw: unknown,
  allowedFolderIds: ReadonlySet<number>
): Map<number, ParsedWorkspaceRowBadgeEntry> {
  const results = new Map<number, ParsedWorkspaceRowBadgeEntry>()
  if (!Array.isArray(raw) || allowedFolderIds.size === 0) return results
  for (const item of raw) {
    if (!item || typeof item !== "object") continue
    const record = item as Record<string, unknown>
    const folderId = record.folderId
    if (
      typeof folderId !== "number" ||
      !Number.isSafeInteger(folderId) ||
      !allowedFolderIds.has(folderId) ||
      results.has(folderId)
    ) {
      continue
    }
    const label = sanitizeWorkspaceRowBadgeLabel(record.label)
    if (!label) continue
    const tone = parseWorkspaceRowBadgeTone(record.tone)
    if (!tone) continue
    results.set(folderId, { label, tone })
  }
  return results
}

export function selectPluginWorkspaceRowBadges(
  plugins: readonly InstalledPlugin[] | undefined,
  locale?: string
): ResolvedPluginWorkspaceRowBadgeDeclaration[] {
  if (!plugins?.length) return []
  const items: ResolvedPluginWorkspaceRowBadgeDeclaration[] = []
  const seenPlugins = new Set<string>()
  for (const plugin of plugins) {
    if (seenPlugins.has(plugin.manifest.id)) continue
    seenPlugins.add(plugin.manifest.id)
    if (!plugin.enabled) continue
    const rawMethods = plugin.manifest.server?.methods
    if (!Array.isArray(rawMethods) || rawMethods.length === 0) continue
    const declaredMethods = new Set(
      rawMethods.filter(
        (method): method is string =>
          typeof method === "string" && method.trim().length > 0
      )
    )
    if (declaredMethods.size === 0) continue
    const badges =
      plugin.manifest.contributes?.workspaceBadges ??
      plugin.manifest.contributes?.workspaceRowBadges
    if (!badges?.length) continue
    const pluginName =
      resolvePluginText(
        plugin.manifest.name,
        plugin.manifest.nameTranslations,
        locale
      ).trim() || plugin.manifest.id
    const seenIds = new Set<string>()
    let pluginValidCount = 0
    for (const badge of badges) {
      if (pluginValidCount >= MAX_PLUGIN_WORKSPACE_ROW_BADGES) break
      if (
        typeof badge.id !== "string" ||
        typeof badge.title !== "string" ||
        typeof badge.method !== "string"
      ) {
        continue
      }
      const id = badge.id.trim()
      const title = resolvePluginText(
        badge.title,
        badge.titleTranslations,
        locale
      ).trim()
      if (!id || !title || seenIds.has(id)) continue
      // Only allow methods explicitly declared in the SAME plugin's server.methods.
      if (!declaredMethods.has(badge.method)) continue
      seenIds.add(id)
      pluginValidCount += 1
      items.push({
        key: pluginWorkspaceRowBadgeKey(plugin.manifest.id, id),
        pluginId: plugin.manifest.id,
        pluginName,
        id,
        title,
        method: badge.method,
      })
    }
  }
  return items
}

export function buildWorkspaceRowBadgeInputs(
  folders: readonly WorkspaceRowBadgeFolderLike[],
  branches?: ReadonlyMap<number, string | null>
): WorkspaceRowBadgeInputItem[] {
  const inputs: WorkspaceRowBadgeInputItem[] = []
  const seen = new Set<number>()
  for (const folder of folders) {
    if (folder.kind === "chat") continue
    if (!Number.isSafeInteger(folder.id) || seen.has(folder.id)) continue
    seen.add(folder.id)
    const parentFolderId =
      typeof folder.parent_id === "number" &&
      Number.isSafeInteger(folder.parent_id)
        ? folder.parent_id
        : null
    const branch = branches?.has(folder.id)
      ? (branches.get(folder.id) ?? null)
      : (folder.git_branch ?? null)
    inputs.push({
      folderId: folder.id,
      parentFolderId,
      branch,
    })
  }
  return inputs
}

export interface ChunkWorkspaceRowBadgeInputsOptions {
  batchSize?: number
  maxBytes?: number
  locale?: string
}

function fitWorkspaceItemToByteLimit(
  item: WorkspaceRowBadgeInputItem,
  baseBytes: number,
  maxBytes: number
): WorkspaceRowBadgeInputItem {
  if (
    item.branch === null ||
    baseBytes + utf8ByteLength(JSON.stringify(item)) <= maxBytes
  ) {
    return item
  }
  // When a single workspace's branch alone overflows the 64 KiB RPC message
  // limit, omit it (`null`) rather than truncating it into a different-looking
  // branch name. Normal branches stay verbatim.
  return { ...item, branch: null }
}

export function chunkWorkspaceRowBadgeInputs(
  workspaces: readonly WorkspaceRowBadgeInputItem[],
  options?: number | ChunkWorkspaceRowBadgeInputsOptions
): WorkspaceRowBadgeInputItem[][] {
  if (workspaces.length === 0) return []
  const resolved =
    typeof options === "number" ? { batchSize: options } : (options ?? {})
  const size =
    typeof resolved.batchSize === "number" &&
    Number.isSafeInteger(resolved.batchSize) &&
    resolved.batchSize > 0
      ? resolved.batchSize
      : WORKSPACE_ROW_BADGE_BATCH_SIZE
  const maxBytes =
    typeof resolved.maxBytes === "number" &&
    Number.isSafeInteger(resolved.maxBytes) &&
    resolved.maxBytes > 0
      ? resolved.maxBytes
      : MAX_WORKSPACE_ROW_BADGE_INPUT_BYTES
  const locale = resolved.locale ?? ""
  const baseBytes = utf8ByteLength(JSON.stringify({ locale, workspaces: [] }))

  const batches: WorkspaceRowBadgeInputItem[][] = []
  let current: WorkspaceRowBadgeInputItem[] = []
  let currentBytes = baseBytes

  for (const rawItem of workspaces) {
    const item = fitWorkspaceItemToByteLimit(rawItem, baseBytes, maxBytes)
    const itemBytes = utf8ByteLength(JSON.stringify(item))
    const nextBytes =
      current.length === 0
        ? baseBytes + itemBytes
        : currentBytes + 1 + itemBytes

    if (
      current.length > 0 &&
      (current.length >= size || nextBytes > maxBytes)
    ) {
      batches.push(current)
      current = [item]
      currentBytes = baseBytes + itemBytes
    } else {
      current.push(item)
      currentBytes = nextBytes
    }
  }
  if (current.length > 0) {
    batches.push(current)
  }
  return batches
}

interface WorkspaceRowBadgeMethodGroup {
  key: string
  pluginId: string
  method: string
}

interface WorkspaceRowBadgesSnapshot {
  transport: Transport
  hostGeneration: number
  resultsByMethod: Map<string, Map<number, ParsedWorkspaceRowBadgeEntry>>
}

const EMPTY_WORKSPACE_ROW_BADGES: ReadonlyMap<
  number,
  readonly ResolvedWorkspaceRowBadge[]
> = new Map()

const EMPTY_WORKSPACE_INPUTS: WorkspaceRowBadgeInputItem[] = []
const EMPTY_DECLARATIONS: readonly ResolvedPluginWorkspaceRowBadgeDeclaration[] =
  []

interface PendingWorkspaceBadgeTask {
  isActive: () => boolean
  run: () => Promise<void>
  onSkip: () => void
}

/**
 * Per-transport bounded concurrency queue shared across refresh epochs.
 * In-flight host RPCs hold their slot until they actually settle so rapid
 * consecutive refreshes on the same host never stack past
 * `WORKSPACE_ROW_BADGE_MAX_CONCURRENCY`, while distinct `Transport` instances
 * maintain independent queues and never block each other.
 */
class WorkspaceBadgeTransportQueue {
  private inFlight = 0
  private readonly queue: PendingWorkspaceBadgeTask[] = []

  enqueue(isActive: () => boolean, fn: () => Promise<void>): () => void {
    let finished = false
    const finish = () => {
      finished = true
    }
    const task: PendingWorkspaceBadgeTask = {
      isActive,
      run: async () => {
        try {
          await fn()
        } finally {
          finish()
        }
      },
      onSkip: finish,
    }
    this.queue.push(task)
    this.drain()
    return () => {
      if (finished) return
      const index = this.queue.indexOf(task)
      if (index >= 0) {
        this.queue.splice(index, 1)
        task.onSkip()
      }
    }
  }

  private drain() {
    while (this.inFlight < WORKSPACE_ROW_BADGE_MAX_CONCURRENCY) {
      const next = this.queue.shift()
      if (!next) return
      if (!next.isActive()) {
        next.onSkip()
        continue
      }
      this.inFlight += 1
      void next.run().finally(() => {
        this.inFlight -= 1
        this.drain()
      })
    }
  }
}

const transportBadgeQueues = new WeakMap<
  Transport,
  WorkspaceBadgeTransportQueue
>()

function getWorkspaceBadgeTransportQueue(
  transport: Transport
): WorkspaceBadgeTransportQueue {
  let queue = transportBadgeQueues.get(transport)
  if (!queue) {
    queue = new WorkspaceBadgeTransportQueue()
    transportBadgeQueues.set(transport, queue)
  }
  return queue
}

function workspaceRowBadgeMethodKey(pluginId: string, method: string) {
  return `${pluginId}\0${method}`
}

function reconcileMethodEntries(
  prev: Map<number, ParsedWorkspaceRowBadgeEntry> | undefined,
  fresh: Map<number, ParsedWorkspaceRowBadgeEntry>
): Map<number, ParsedWorkspaceRowBadgeEntry> {
  if (!prev) return fresh
  let allSame = prev.size === fresh.size
  const reconciled = new Map<number, ParsedWorkspaceRowBadgeEntry>()
  for (const [folderId, entry] of fresh) {
    const existing = prev.get(folderId)
    if (
      existing &&
      existing.label === entry.label &&
      existing.tone === entry.tone
    ) {
      reconciled.set(folderId, existing)
    } else {
      allSame = false
      reconciled.set(folderId, entry)
    }
  }
  return allSame ? prev : reconciled
}

function areBadgeRecordsEqual(
  a: ResolvedWorkspaceRowBadge,
  b: ResolvedWorkspaceRowBadge
): boolean {
  return (
    a.key === b.key &&
    a.pluginId === b.pluginId &&
    a.pluginName === b.pluginName &&
    a.badgeId === b.badgeId &&
    a.title === b.title &&
    a.folderId === b.folderId &&
    a.label === b.label &&
    a.tone === b.tone
  )
}

function reconcileWorkspaceRowBadgeMap(
  prevMap: ReadonlyMap<number, readonly ResolvedWorkspaceRowBadge[]>,
  declarations: readonly ResolvedPluginWorkspaceRowBadgeDeclaration[],
  workspaces: readonly WorkspaceRowBadgeInputItem[],
  resultsByMethod: ReadonlyMap<
    string,
    ReadonlyMap<number, ParsedWorkspaceRowBadgeEntry>
  > | null
): ReadonlyMap<number, readonly ResolvedWorkspaceRowBadge[]> {
  if (
    !resultsByMethod ||
    declarations.length === 0 ||
    workspaces.length === 0
  ) {
    return EMPTY_WORKSPACE_ROW_BADGES
  }
  const byFolder = new Map<number, readonly ResolvedWorkspaceRowBadge[]>()
  let allFoldersSame = true

  for (const workspace of workspaces) {
    const prevList = prevMap.get(workspace.folderId)
    let folderBadges: ResolvedWorkspaceRowBadge[] | undefined
    for (const decl of declarations) {
      const methodKey = workspaceRowBadgeMethodKey(decl.pluginId, decl.method)
      const entry = resultsByMethod.get(methodKey)?.get(workspace.folderId)
      if (!entry) continue
      if (!folderBadges) folderBadges = []
      const candidate: ResolvedWorkspaceRowBadge = {
        key: decl.key,
        pluginId: decl.pluginId,
        pluginName: decl.pluginName,
        badgeId: decl.id,
        title: decl.title,
        folderId: workspace.folderId,
        label: entry.label,
        tone: entry.tone,
      }
      const prevBadge = prevList?.[folderBadges.length]
      folderBadges.push(
        prevBadge && areBadgeRecordsEqual(prevBadge, candidate)
          ? prevBadge
          : candidate
      )
    }
    if (folderBadges && folderBadges.length > 0) {
      if (
        prevList &&
        prevList.length === folderBadges.length &&
        folderBadges.every((item, idx) => item === prevList[idx])
      ) {
        byFolder.set(workspace.folderId, prevList)
      } else {
        allFoldersSame = false
        byFolder.set(workspace.folderId, folderBadges)
      }
    } else if (prevList && prevList.length > 0) {
      allFoldersSame = false
    }
  }

  if (byFolder.size === 0) return EMPTY_WORKSPACE_ROW_BADGES
  if (allFoldersSame && byFolder.size === prevMap.size) {
    return prevMap
  }
  return byFolder
}

export function useWorkspaceRowBadges(
  workspaces: readonly WorkspaceRowBadgeInputItem[],
  locale: string
): ReadonlyMap<number, readonly ResolvedWorkspaceRowBadge[]> {
  const {
    data: hostPlugins,
    transport,
    hostGeneration,
    version: catalogVersion,
  } = useHostPlugins(true)
  const [snapshot, setSnapshot] = useState<WorkspaceRowBadgesSnapshot>()

  const declarations = useMemo(() => {
    const selected = selectPluginWorkspaceRowBadges(hostPlugins, locale)
    return selected.length > 0 ? selected : EMPTY_DECLARATIONS
  }, [hostPlugins, locale])

  const methodGroupsSignature = useMemo(() => {
    const groups: WorkspaceRowBadgeMethodGroup[] = []
    const seen = new Set<string>()
    for (const decl of declarations) {
      const key = workspaceRowBadgeMethodKey(decl.pluginId, decl.method)
      if (seen.has(key)) continue
      seen.add(key)
      groups.push({ key, pluginId: decl.pluginId, method: decl.method })
    }
    return JSON.stringify(groups)
  }, [declarations])

  const stableMethodGroups = useMemo<WorkspaceRowBadgeMethodGroup[]>(
    () => JSON.parse(methodGroupsSignature) as WorkspaceRowBadgeMethodGroup[],
    [methodGroupsSignature]
  )

  const workspaceSignature = useMemo(
    () => JSON.stringify(workspaces),
    [workspaces]
  )

  const stableWorkspaces = useMemo<WorkspaceRowBadgeInputItem[]>(() => {
    if (workspaceSignature === "[]") return EMPTY_WORKSPACE_INPUTS
    return JSON.parse(workspaceSignature) as WorkspaceRowBadgeInputItem[]
  }, [workspaceSignature])

  // P2-4: debounce workspaceSignature changes (150ms) so cold-start Git HEAD
  // arrivals across multiple repos coalesce into a single batched RPC round,
  // while reusing unchanged WorkspaceRowBadgeInputItem object references.
  const [debouncedWorkspaces, setDebouncedWorkspaces] = useState<{
    signature: string
    items: WorkspaceRowBadgeInputItem[]
  }>({
    signature: "[]",
    items: EMPTY_WORKSPACE_INPUTS,
  })

  useEffect(() => {
    if (stableMethodGroups.length === 0) return
    if (stableWorkspaces.length === 0) {
      if (debouncedWorkspaces.items.length === 0) return
      const timer = setTimeout(() => {
        setDebouncedWorkspaces((prev) =>
          prev.items.length === 0
            ? prev
            : { signature: "[]", items: EMPTY_WORKSPACE_INPUTS }
        )
      }, 0)
      return () => clearTimeout(timer)
    }
    if (workspaceSignature === debouncedWorkspaces.signature) return
    const timer = setTimeout(() => {
      setDebouncedWorkspaces((prev) => {
        if (prev.signature === workspaceSignature) return prev
        const prevById = new Map(
          prev.items.map((item) => [item.folderId, item])
        )
        const nextItems = stableWorkspaces.map((item) => {
          const existing = prevById.get(item.folderId)
          if (
            existing &&
            existing.parentFolderId === item.parentFolderId &&
            existing.branch === item.branch
          ) {
            return existing
          }
          return item
        })
        return { signature: workspaceSignature, items: nextItems }
      })
    }, WORKSPACE_ROW_BADGE_DEBOUNCE_MS)
    return () => clearTimeout(timer)
  }, [
    debouncedWorkspaces.items.length,
    debouncedWorkspaces.signature,
    stableMethodGroups.length,
    stableWorkspaces,
    workspaceSignature,
  ])

  const isDebouncingWorkspaces =
    stableMethodGroups.length > 0 &&
    stableWorkspaces.length > 0 &&
    workspaceSignature !== debouncedWorkspaces.signature

  const activeWorkspaces =
    stableWorkspaces.length === 0
      ? EMPTY_WORKSPACE_INPUTS
      : debouncedWorkspaces.items

  useEffect(() => {
    if (!transport || typeof transport.call !== "function") return
    let active = true

    if (isDebouncingWorkspaces) {
      return () => {
        active = false
      }
    }

    if (stableMethodGroups.length === 0 || activeWorkspaces.length === 0) {
      if (stableWorkspaces.length === 0 || stableMethodGroups.length === 0) {
        void Promise.resolve().then(() => {
          if (active) setSnapshot((prev) => (prev ? undefined : prev))
        })
      }
      return () => {
        active = false
      }
    }

    const batches = chunkWorkspaceRowBadgeInputs(activeWorkspaces, { locale })
    const epochResults = new Map<
      string,
      Map<number, ParsedWorkspaceRowBadgeEntry>
    >()
    const settledGroups = new Set<string>()

    const commit = () => {
      if (!active) return
      setSnapshot((prev) => {
        const sameHost =
          prev?.transport === transport &&
          prev.hostGeneration === hostGeneration
        const combined = new Map<
          string,
          Map<number, ParsedWorkspaceRowBadgeEntry>
        >()
        let allSame = sameHost
        for (const group of stableMethodGroups) {
          const prevGroupMap = sameHost
            ? prev.resultsByMethod.get(group.key)
            : undefined
          if (settledGroups.has(group.key)) {
            const fresh = epochResults.get(group.key)
            if (fresh && fresh.size > 0) {
              const reconciled = reconcileMethodEntries(prevGroupMap, fresh)
              if (reconciled !== prevGroupMap) allSame = false
              combined.set(group.key, reconciled)
            } else if (prevGroupMap && prevGroupMap.size > 0) {
              allSame = false
            }
          } else if (prevGroupMap && prevGroupMap.size > 0) {
            combined.set(group.key, prevGroupMap)
          }
        }
        if (allSame && prev && combined.size === prev.resultsByMethod.size) {
          return prev
        }
        return { transport, hostGeneration, resultsByMethod: combined }
      })
    }

    const queue = getWorkspaceBadgeTransportQueue(transport)
    const cancelQueued: (() => void)[] = []

    for (const group of stableMethodGroups) {
      const cancel = queue.enqueue(
        () => active,
        async () => {
          const merged = new Map<number, ParsedWorkspaceRowBadgeEntry>()
          for (const batch of batches) {
            if (!active) return
            const allowedIds = new Set(batch.map((item) => item.folderId))
            try {
              const raw = await transport.call<unknown>("host_plugins_call", {
                pluginId: group.pluginId,
                method: group.method,
                input: {
                  locale,
                  workspaces: batch,
                } satisfies WorkspaceRowBadgeInput,
              })
              if (!active) return
              const parsed = parseWorkspaceRowBadgeResults(raw, allowedIds)
              for (const [folderId, entry] of parsed) {
                if (!merged.has(folderId)) merged.set(folderId, entry)
              }
            } catch {
              // Isolate failing plugin methods / batches so other badges and
              // the sidebar continue rendering cleanly.
            }
          }
          if (!active) return
          epochResults.set(group.key, merged)
          settledGroups.add(group.key)
          commit()
        }
      )
      cancelQueued.push(cancel)
    }

    return () => {
      active = false
      for (const cancel of cancelQueued) {
        cancel()
      }
    }
  }, [
    activeWorkspaces,
    catalogVersion,
    hostGeneration,
    isDebouncingWorkspaces,
    locale,
    stableMethodGroups,
    stableWorkspaces.length,
    transport,
  ])

  const activeResultsByMethod =
    transport &&
    snapshot &&
    snapshot.transport === transport &&
    snapshot.hostGeneration === hostGeneration
      ? snapshot.resultsByMethod
      : null

  // Reconcile the derived badge map while preserving unchanged per-folder array
  // and badge object references across partial updates so memoized FolderHeader
  // rows do not re-render unnecessarily.
  const [resolvedState, setResolvedState] = useState<{
    transport: Transport | null
    hostGeneration: number
    declarations: readonly ResolvedPluginWorkspaceRowBadgeDeclaration[]
    workspaces: readonly WorkspaceRowBadgeInputItem[]
    resultsByMethod: ReadonlyMap<
      string,
      ReadonlyMap<number, ParsedWorkspaceRowBadgeEntry>
    > | null
    byFolder: ReadonlyMap<number, readonly ResolvedWorkspaceRowBadge[]>
  }>({
    transport: null,
    hostGeneration: -1,
    declarations: EMPTY_DECLARATIONS,
    workspaces: EMPTY_WORKSPACE_INPUTS,
    resultsByMethod: null,
    byFolder: EMPTY_WORKSPACE_ROW_BADGES,
  })

  if (
    resolvedState.transport !== transport ||
    resolvedState.hostGeneration !== hostGeneration ||
    resolvedState.declarations !== declarations ||
    resolvedState.workspaces !== stableWorkspaces ||
    resolvedState.resultsByMethod !== activeResultsByMethod
  ) {
    const nextByFolder = reconcileWorkspaceRowBadgeMap(
      resolvedState.transport === transport &&
        resolvedState.hostGeneration === hostGeneration
        ? resolvedState.byFolder
        : EMPTY_WORKSPACE_ROW_BADGES,
      declarations,
      stableWorkspaces,
      activeResultsByMethod
    )
    setResolvedState({
      transport,
      hostGeneration,
      declarations,
      workspaces: stableWorkspaces,
      resultsByMethod: activeResultsByMethod,
      byFolder: nextByFolder,
    })
    return nextByFolder
  }

  return resolvedState.byFolder
}
