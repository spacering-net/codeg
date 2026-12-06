"use client"

import { useCallback, useMemo, useSyncExternalStore } from "react"
import type { Transport } from "@/lib/transport"
import { getHostGeneration, useHostSnapshot } from "./transport-scope"
import {
  ACTIVITY_CHANGED,
  CATALOG_CHANGED,
  SETTINGS_CHANGED,
  type InstalledPlugin,
  type PluginSettingsChangedEvent,
  type PluginTurn,
} from "./types"

const CATALOG_RESOURCE_KEY = "catalog"
export const MAX_IDLE_STORE_ENTRIES = 64

export interface ResourceSnapshot<T> {
  data?: T
  error?: unknown
  version?: number
}

const EMPTY_SNAPSHOT: ResourceSnapshot<never> = Object.freeze({})

interface EventChannel {
  handlers: Set<(payload: unknown) => void>
  unsubscribe: (() => void) | null
  token: number
}

export type ResourceEventResolution<T> =
  | { action: "ignore" }
  | { action: "reload" }
  | { action: "update"; data: T }

interface ResourceEntry<T = unknown, E = unknown> {
  key: string
  event: string
  load: (transport: Transport) => Promise<T>
  matches?: (payload: E) => boolean
  applyEvent?: (
    current: T | undefined,
    payload: E
  ) => ResourceEventResolution<T>
  mergeLoaded?: (current: T | undefined, loaded: T) => T
  secondaryEvents?: readonly string[]
  snapshot: ResourceSnapshot<T>
  listeners: Set<() => void>
  inFlight: Promise<void> | null
  pendingRefresh: boolean
  pendingVersionBump: boolean
  hasAttempted: boolean
  requestSeq: number
  version: number
  lastUsedAt: number
  eventHandler: ((payload: unknown) => void) | null
  reconnectHandler: (() => void) | null
}

interface SettingsTracking {
  allRevision: number
  byPlugin: Map<string, number>
  listeners: Set<(event: PluginSettingsChangedEvent) => void>
  detachEvent: (() => void) | null
}

interface TransportStore {
  transport: Transport
  generation: number
  accessSeq: number
  catalogInvalidationEpoch: number
  catalogSyncPending: boolean
  catalogNeedsRevalidation: boolean
  catalogInvalidatedListeners: Set<(epoch: number) => void>
  catalogInvalidatedDetach: (() => void) | null
  catalogChangeListeners: Set<(catalog: InstalledPlugin[] | undefined) => void>
  resources: Map<string, ResourceEntry>
  eventChannels: Map<string, EventChannel>
  reconnectHandlers: Set<() => void>
  unsubReconnect: (() => void) | null
  settings: SettingsTracking
}

const transportStores = new WeakMap<Transport, TransportStore>()

function createTransportStore(
  transport: Transport,
  generation: number
): TransportStore {
  return {
    transport,
    generation,
    accessSeq: 0,
    catalogInvalidationEpoch: 0,
    catalogSyncPending: false,
    catalogNeedsRevalidation: false,
    catalogInvalidatedListeners: new Set(),
    catalogInvalidatedDetach: null,
    catalogChangeListeners: new Set(),
    resources: new Map(),
    eventChannels: new Map(),
    reconnectHandlers: new Set(),
    unsubReconnect: null,
    settings: {
      allRevision: 0,
      byPlugin: new Map(),
      listeners: new Set(),
      detachEvent: null,
    },
  }
}

function notifyCatalogInvalidated(store: TransportStore): void {
  store.catalogInvalidationEpoch += 1
  store.catalogSyncPending = true
  const epoch = store.catalogInvalidationEpoch
  for (const listener of [...store.catalogInvalidatedListeners]) {
    try {
      listener(epoch)
    } catch {
      // Keep notifying other listeners.
    }
  }
}

function notifyCatalogChange(
  store: TransportStore,
  catalog: InstalledPlugin[] | undefined
): void {
  for (const listener of [...store.catalogChangeListeners]) {
    try {
      listener(catalog)
    } catch {
      // Keep notifying other listeners.
    }
  }
}

function touchEntry(store: TransportStore, entry: ResourceEntry): void {
  store.accessSeq += 1
  entry.lastUsedAt = store.accessSeq
}

/**
 * P2 bounded idle-cache eviction: keep at most `MAX_IDLE_STORE_ENTRIES`
 * unsubscribed (`listeners.size === 0 && inFlight === null`) entries per
 * transport, evicting the least-recently-used idle entries first.
 */
function evictIdleResourceEntries(
  store: TransportStore,
  excludeKey?: string
): void {
  const idle: ResourceEntry[] = []
  for (const entry of store.resources.values()) {
    if (
      entry.key !== excludeKey &&
      entry.listeners.size === 0 &&
      entry.inFlight === null
    ) {
      idle.push(entry)
    }
  }
  const excess = idle.length - MAX_IDLE_STORE_ENTRIES
  if (excess <= 0) return
  idle.sort((a, b) => a.lastUsedAt - b.lastUsedAt)
  for (let i = 0; i < excess; i += 1) {
    store.resources.delete(idle[i]!.key)
  }
}

function teardownTransportStore(store: TransportStore) {
  store.catalogInvalidatedDetach?.()
  store.catalogInvalidatedDetach = null
  store.catalogInvalidatedListeners.clear()
  store.catalogChangeListeners.clear()
  store.catalogSyncPending = false
  store.catalogNeedsRevalidation = false
  store.settings.detachEvent?.()
  store.settings.detachEvent = null
  store.settings.listeners.clear()
  store.settings.byPlugin.clear()
  store.settings.allRevision = 0
  for (const channel of store.eventChannels.values()) {
    channel.token += 1
    channel.unsubscribe?.()
    channel.unsubscribe = null
    channel.handlers.clear()
  }
  store.eventChannels.clear()
  store.unsubReconnect?.()
  store.unsubReconnect = null
  store.reconnectHandlers.clear()
  for (const entry of store.resources.values()) {
    entry.listeners.clear()
    entry.eventHandler = null
    entry.reconnectHandler = null
    entry.pendingRefresh = false
    entry.inFlight = null
    entry.requestSeq += 1
  }
  store.resources.clear()
}

function getOrCreateTransportStore(
  transport: Transport,
  generation: number
): TransportStore {
  const existing = transportStores.get(transport)
  if (existing) {
    if (existing.generation === generation) {
      return existing
    }
    teardownTransportStore(existing)
  }
  const created = createTransportStore(transport, generation)
  transportStores.set(transport, created)
  return created
}

function notifyEntry<T, E>(entry: ResourceEntry<T, E>) {
  for (const listener of [...entry.listeners]) {
    try {
      listener()
    } catch {
      // Keep notifying other subscribers.
    }
  }
}

function triggerFetch<T, E>(
  store: TransportStore,
  entry: ResourceEntry<T, E>,
  bumpVersion = false
) {
  if (typeof store.transport.call !== "function") return
  if (entry.inFlight) {
    entry.pendingRefresh = true
    if (bumpVersion) {
      entry.pendingVersionBump = true
    }
    return
  }
  entry.hasAttempted = true
  if (bumpVersion) {
    entry.version += 1
  }
  const requestVersion = entry.version
  const seq = ++entry.requestSeq
  const invalidationEpochAtStart =
    entry.key === CATALOG_RESOURCE_KEY ? store.catalogInvalidationEpoch : 0
  const promise = Promise.resolve()
    .then(() => entry.load(store.transport))
    .then(
      (data) => {
        if (
          transportStores.get(store.transport) === store &&
          entry.requestSeq === seq
        ) {
          const nextData = entry.mergeLoaded
            ? entry.mergeLoaded(entry.snapshot.data, data)
            : data
          if (
            entry.key === CATALOG_RESOURCE_KEY &&
            store.catalogInvalidationEpoch === invalidationEpochAtStart &&
            !entry.pendingRefresh
          ) {
            store.catalogSyncPending = false
            store.catalogNeedsRevalidation = false
          }
          entry.snapshot = { data: nextData, version: requestVersion }
          notifyEntry(entry)
          if (entry.key === CATALOG_RESOURCE_KEY) {
            notifyCatalogChange(
              store,
              Array.isArray(nextData)
                ? (nextData as InstalledPlugin[])
                : undefined
            )
          }
        }
      },
      (error: unknown) => {
        if (
          transportStores.get(store.transport) === store &&
          entry.requestSeq === seq
        ) {
          entry.snapshot = { error, version: requestVersion }
          notifyEntry(entry)
        }
      }
    )
    .finally(() => {
      if (entry.inFlight === promise) {
        entry.inFlight = null
      }
      if (
        entry.pendingRefresh &&
        entry.listeners.size > 0 &&
        transportStores.get(store.transport) === store
      ) {
        const shouldBump = entry.pendingVersionBump
        entry.pendingRefresh = false
        entry.pendingVersionBump = false
        triggerFetch(store, entry, shouldBump)
      } else if (
        entry.listeners.size === 0 &&
        transportStores.get(store.transport) === store
      ) {
        touchEntry(store, entry as ResourceEntry)
        evictIdleResourceEntries(store)
      }
    })
  entry.inFlight = promise
}

function attachEventHandler(
  store: TransportStore,
  event: string,
  handler: (payload: unknown) => void,
  onSubscribed?: () => void
): () => void {
  let channel = store.eventChannels.get(event)
  if (!channel) {
    channel = { handlers: new Set(), unsubscribe: null, token: 0 }
    store.eventChannels.set(event, channel)
  }
  const wasEmpty = channel.handlers.size === 0
  channel.handlers.add(handler)

  if (wasEmpty && typeof store.transport.subscribe === "function") {
    const token = ++channel.token
    const currentChannel = channel
    void Promise.resolve()
      .then(() =>
        store.transport.subscribe<unknown>(event, (payload) => {
          if (
            event === CATALOG_CHANGED &&
            transportStores.get(store.transport) === store
          ) {
            notifyCatalogInvalidated(store)
          }
          for (const listener of [...currentChannel.handlers]) {
            listener(payload)
          }
        })
      )
      .then(
        (stop) => {
          if (
            transportStores.get(store.transport) === store &&
            currentChannel.token === token &&
            currentChannel.handlers.size > 0
          ) {
            currentChannel.unsubscribe = stop
            onSubscribed?.()
          } else {
            stop()
          }
        },
        () => undefined
      )
  }

  return () => {
    const active = store.eventChannels.get(event)
    if (!active) return
    active.handlers.delete(handler)
    if (active.handlers.size === 0) {
      active.token += 1
      active.unsubscribe?.()
      active.unsubscribe = null
      store.eventChannels.delete(event)
    }
  }
}

function attachReconnectHandler(
  store: TransportStore,
  handler: () => void
): () => void {
  const wasEmpty = store.reconnectHandlers.size === 0
  store.reconnectHandlers.add(handler)
  if (wasEmpty && typeof store.transport.onReconnect === "function") {
    store.unsubReconnect = store.transport.onReconnect(() => {
      for (const listener of [...store.reconnectHandlers]) {
        listener()
      }
    })
  }
  return () => {
    store.reconnectHandlers.delete(handler)
    if (store.reconnectHandlers.size === 0) {
      store.unsubReconnect?.()
      store.unsubReconnect = null
    }
  }
}

function getOrCreateResourceEntry<T, E>(
  store: TransportStore,
  key: string,
  event: string,
  load: (transport: Transport) => Promise<T>,
  matches?: (payload: E) => boolean,
  applyEvent?: (
    current: T | undefined,
    payload: E
  ) => ResourceEventResolution<T>,
  secondaryEvents?: readonly string[],
  mergeLoaded?: (current: T | undefined, loaded: T) => T
): ResourceEntry<T, E> {
  const existing = store.resources.get(key) as ResourceEntry<T, E> | undefined
  if (existing) {
    existing.load = load
    existing.matches = matches
    existing.applyEvent = applyEvent
    existing.mergeLoaded = mergeLoaded
    existing.secondaryEvents = secondaryEvents
    touchEntry(store, existing as ResourceEntry)
    return existing
  }
  store.accessSeq += 1
  const created: ResourceEntry<T, E> = {
    key,
    event,
    load,
    matches,
    applyEvent,
    mergeLoaded,
    secondaryEvents,
    snapshot: EMPTY_SNAPSHOT as ResourceSnapshot<T>,
    listeners: new Set(),
    inFlight: null,
    pendingRefresh: false,
    pendingVersionBump: false,
    hasAttempted: false,
    requestSeq: 0,
    version: 0,
    lastUsedAt: store.accessSeq,
    eventHandler: null,
    reconnectHandler: null,
  }
  store.resources.set(key, created as ResourceEntry)
  evictIdleResourceEntries(store, key)
  return created
}

function subscribeResource<T, E>(
  store: TransportStore,
  entry: ResourceEntry<T, E>,
  listener: () => void
): () => void {
  const wasEmpty = entry.listeners.size === 0
  entry.listeners.add(listener)
  touchEntry(store, entry as ResourceEntry)

  let detachEvent: (() => void) | null = null
  let detachSecondaryEvents: (() => void)[] = []
  let detachReconnect: (() => void) | null = null

  if (wasEmpty) {
    const onEvent = (payload: unknown) => {
      if (entry.applyEvent) {
        const resolution = entry.applyEvent(entry.snapshot.data, payload as E)
        if (resolution.action === "ignore") return
        if (resolution.action === "update") {
          entry.version += 1
          entry.snapshot = { data: resolution.data, version: entry.version }
          entry.hasAttempted = true
          if (entry.inFlight) {
            entry.pendingRefresh = true
          }
          notifyEntry(entry)
          return
        }
        triggerFetch(store, entry, true)
        return
      }
      if (!entry.matches || entry.matches(payload as E)) {
        triggerFetch(store, entry, true)
      }
    }
    const onSecondaryEvent = () => {
      triggerFetch(store, entry, true)
    }
    const onReconnect = () => {
      triggerFetch(store, entry, true)
    }
    entry.eventHandler = onEvent
    entry.reconnectHandler = onReconnect

    detachReconnect = attachReconnectHandler(store, onReconnect)
    detachEvent = attachEventHandler(store, entry.event, onEvent, () => {
      // Only fetch on subscribe completion if no initial load has been
      // attempted yet or an invalidation arrived during subscription setup.
      if (
        entry.listeners.size > 0 &&
        (!entry.hasAttempted || entry.pendingRefresh)
      ) {
        entry.pendingRefresh = false
        triggerFetch(store, entry)
      }
    })
    if (entry.secondaryEvents?.length) {
      detachSecondaryEvents = entry.secondaryEvents.map((secondaryEvent) =>
        attachEventHandler(store, secondaryEvent, onSecondaryEvent)
      )
    }

    if (!entry.hasAttempted) {
      triggerFetch(store, entry)
    }
  }

  // Store detach closures on the entry when first activated so the last
  // subscriber to leave tears them down cleanly.
  const entryDetach = entry as ResourceEntry<T, E> & {
    _detachEvent?: (() => void) | null
    _detachSecondaryEvents?: (() => void)[]
    _detachReconnect?: (() => void) | null
  }
  if (wasEmpty) {
    entryDetach._detachEvent = detachEvent
    entryDetach._detachSecondaryEvents = detachSecondaryEvents
    entryDetach._detachReconnect = detachReconnect
  }

  return () => {
    entry.listeners.delete(listener)
    if (entry.listeners.size === 0) {
      entryDetach._detachEvent?.()
      entryDetach._detachEvent = null
      for (const detach of entryDetach._detachSecondaryEvents ?? []) {
        detach()
      }
      entryDetach._detachSecondaryEvents = []
      entryDetach._detachReconnect?.()
      entryDetach._detachReconnect = null
      entry.eventHandler = null
      entry.reconnectHandler = null
      entry.hasAttempted = false
      entry.pendingRefresh = false
      if (
        entry.key === CATALOG_RESOURCE_KEY &&
        typeof store.transport.call === "function"
      ) {
        // P1-2: Detaching the last CATALOG_CHANGED listener can miss
        // cross-process revocations or reinstalls; invalidate any pre-detach
        // in-flight `host_plugins_list` so it can never clear revalidation or
        // write stale catalog data after disconnect.
        entry.requestSeq += 1
        entry.inFlight = null
        store.catalogInvalidationEpoch += 1
        store.catalogNeedsRevalidation = true
        store.catalogSyncPending = true
      }
      touchEntry(store, entry as ResourceEntry)
      evictIdleResourceEntries(store)
    }
  }
}

/**
 * Synchronously inspect the shared catalog snapshot for `transport` to check
 * whether `pluginId` is still enabled (P1-2 live revocation guard).
 *
 * Returns `true` when loaded & enabled, `false` when loaded & disabled/removed,
 * or `null` when no catalog array snapshot is available yet for this transport.
 */
export function getHostPluginIdentityInStore(
  transport: Transport | null | undefined,
  pluginId: string,
  generation?: number
): string | false | null {
  if (!transport) return false
  const store = transportStores.get(transport)
  if (!store) return null
  if (generation !== undefined && store.generation !== generation) {
    return false
  }
  const entry = store.resources.get(CATALOG_RESOURCE_KEY)
  if (!entry || !Array.isArray(entry.snapshot.data)) return null
  const catalog = entry.snapshot.data as InstalledPlugin[]
  const match = catalog.find(
    (plugin) => plugin.manifest.id === pluginId && plugin.enabled
  )
  if (!match) return false
  if (
    typeof match.activationGeneration === "number" &&
    Number.isSafeInteger(match.activationGeneration)
  ) {
    return `gen:${match.activationGeneration}`
  }
  return `${match.manifest.version}|${match.reviewFingerprint ?? ""}|${match.installedAt ?? ""}`
}

export function isHostPluginEnabledInStore(
  transport: Transport | null | undefined,
  pluginId: string,
  generation?: number
): boolean | null {
  const identity = getHostPluginIdentityInStore(transport, pluginId, generation)
  if (identity === null) return null
  return identity !== false
}

export function getCatalogInvalidationEpoch(
  transport: Transport | null | undefined,
  generation?: number
): number {
  if (!transport) return 0
  const store = transportStores.get(transport)
  if (!store) return 0
  if (generation !== undefined && store.generation !== generation) return 0
  return store.catalogInvalidationEpoch
}

export function isCatalogSyncPending(
  transport: Transport | null | undefined,
  generation?: number
): boolean {
  if (!transport) return false
  const store = transportStores.get(transport)
  if (!store) return false
  if (generation !== undefined && store.generation !== generation) return false
  return store.catalogSyncPending || store.catalogNeedsRevalidation
}

export function isCatalogRevalidating(
  transport: Transport | null | undefined,
  generation?: number
): boolean {
  if (!transport) return false
  const store = transportStores.get(transport)
  if (!store) return false
  if (generation !== undefined && store.generation !== generation) return false
  return store.catalogNeedsRevalidation
}

const noopCatalogHandler = () => {}

export function subscribeCatalogInvalidated(
  transport: Transport,
  generation: number,
  listener: (epoch: number) => void
): () => void {
  const store = getOrCreateTransportStore(transport, generation)
  const wasEmpty = store.catalogInvalidatedListeners.size === 0
  store.catalogInvalidatedListeners.add(listener)
  if (wasEmpty) {
    store.catalogInvalidatedDetach = attachEventHandler(
      store,
      CATALOG_CHANGED,
      noopCatalogHandler
    )
  }
  return () => {
    store.catalogInvalidatedListeners.delete(listener)
    if (store.catalogInvalidatedListeners.size === 0) {
      store.catalogInvalidatedDetach?.()
      store.catalogInvalidatedDetach = null
    }
  }
}

export function subscribeHostCatalogChange(
  transport: Transport,
  generation: number,
  listener: (catalog: InstalledPlugin[] | undefined) => void
): () => void {
  const store = getOrCreateTransportStore(transport, generation)
  store.catalogChangeListeners.add(listener)
  return () => {
    store.catalogChangeListeners.delete(listener)
  }
}

export function __getResourceCacheSizeForTests(transport: Transport): number {
  return transportStores.get(transport)?.resources.size ?? 0
}

function loadCatalog(transport: Transport): Promise<InstalledPlugin[]> {
  return transport.call<InstalledPlugin[]>("host_plugins_list")
}

function noopSubscribe(): () => void {
  return () => {}
}

function getEmptySnapshot<T>(): ResourceSnapshot<T> {
  return EMPTY_SNAPSHOT as ResourceSnapshot<T>
}

export function useTransportResource<T, E>(
  transport: Transport | null,
  generation: number,
  enabled: boolean,
  key: string,
  event: string,
  load: (transport: Transport) => Promise<T>,
  matches?: (payload: E) => boolean,
  applyEvent?: (
    current: T | undefined,
    payload: E
  ) => ResourceEventResolution<T>,
  secondaryEvents?: readonly string[],
  mergeLoaded?: (current: T | undefined, loaded: T) => T
) {
  const activeStore =
    enabled && transport
      ? getOrCreateTransportStore(transport, generation)
      : null
  const entry = activeStore
    ? getOrCreateResourceEntry(
        activeStore,
        key,
        event,
        load,
        matches,
        applyEvent,
        secondaryEvents,
        mergeLoaded
      )
    : null

  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!activeStore || !entry) return noopSubscribe()
      return subscribeResource(activeStore, entry, onStoreChange)
    },
    [activeStore, entry]
  )

  const getSnapshot = useCallback((): ResourceSnapshot<T> => {
    if (!entry) return getEmptySnapshot<T>()
    return entry.snapshot
  }, [entry])

  const snapshot = useSyncExternalStore(
    subscribe,
    getSnapshot,
    getEmptySnapshot<T>
  )

  const refresh = useCallback(() => {
    if (!activeStore || !entry) return
    triggerFetch(activeStore, entry, true)
  }, [activeStore, entry])

  return useMemo(
    () => ({
      data: snapshot.data,
      error: snapshot.error,
      version: snapshot.version ?? 0,
      refresh,
      transport: enabled ? transport : null,
      hostGeneration: generation,
    }),
    [
      snapshot.data,
      snapshot.error,
      snapshot.version,
      refresh,
      enabled,
      transport,
      generation,
    ]
  )
}

export function setHostPluginsCacheData(
  transport: Transport,
  data: InstalledPlugin[],
  generation?: number
): void {
  const expectedGeneration = generation ?? getHostGeneration()
  const existing = transportStores.get(transport)
  if (existing && existing.generation !== expectedGeneration) {
    return
  }
  const store = getOrCreateTransportStore(transport, expectedGeneration)
  const entry = getOrCreateResourceEntry(
    store,
    CATALOG_RESOURCE_KEY,
    CATALOG_CHANGED,
    loadCatalog
  )
  entry.requestSeq += 1
  entry.version += 1
  entry.snapshot = { data, version: entry.version }
  entry.hasAttempted = true
  entry.pendingRefresh = false
  entry.pendingVersionBump = false
  store.catalogSyncPending = false
  store.catalogNeedsRevalidation = false
  notifyEntry(entry)
  notifyCatalogChange(store, data)
}

export function invalidateHostPluginsCache(
  transport: Transport,
  generation?: number
): void {
  const store = transportStores.get(transport)
  if (!store) return
  if (generation !== undefined && store.generation !== generation) return
  notifyCatalogInvalidated(store)
  for (const [key, entry] of store.resources.entries()) {
    if (
      key !== CATALOG_RESOURCE_KEY &&
      !key.startsWith("client-html:") &&
      !key.startsWith("panel-text:")
    ) {
      continue
    }
    if (entry.listeners.size > 0) {
      triggerFetch(store, entry, true)
    } else {
      entry.hasAttempted = false
      entry.snapshot = EMPTY_SNAPSHOT
    }
  }
}

function isSettingsChangedPayload(
  payload: unknown
): payload is PluginSettingsChangedEvent {
  return (
    typeof payload === "object" &&
    payload !== null &&
    typeof (payload as { pluginId?: unknown }).pluginId === "string" &&
    typeof (payload as { revision?: unknown }).revision === "number"
  )
}

function subscribeStoreSettingsChanged(
  store: TransportStore,
  listener: (event: PluginSettingsChangedEvent) => void
): () => void {
  const { settings } = store
  const wasEmpty = settings.listeners.size === 0
  settings.listeners.add(listener)

  if (wasEmpty) {
    settings.detachEvent = attachEventHandler(
      store,
      SETTINGS_CHANGED,
      (payload) => {
        if (!isSettingsChangedPayload(payload)) return
        settings.allRevision += 1
        const prev = settings.byPlugin.get(payload.pluginId) ?? 0
        const next = Math.max(
          prev + 1,
          Number.isFinite(payload.revision) ? payload.revision : 0
        )
        settings.byPlugin.set(payload.pluginId, next)
        for (const fn of [...settings.listeners]) {
          try {
            fn(payload)
          } catch {
            // Keep notifying remaining listeners.
          }
        }
      }
    )
  }

  return () => {
    settings.listeners.delete(listener)
    if (settings.listeners.size === 0) {
      settings.detachEvent?.()
      settings.detachEvent = null
    }
  }
}

export function subscribePluginSettingsChanged(
  transport: Transport,
  listener: (event: PluginSettingsChangedEvent) => void,
  generation?: number
): () => void {
  const store = getOrCreateTransportStore(
    transport,
    generation ?? getHostGeneration()
  )
  return subscribeStoreSettingsChanged(store, listener)
}

function getZeroRevision(): number {
  return 0
}

export function usePluginSettingsRevision(pluginId?: string): number {
  const hostSnapshot = useHostSnapshot()
  const activeStore = hostSnapshot.transport
    ? getOrCreateTransportStore(hostSnapshot.transport, hostSnapshot.generation)
    : null

  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!activeStore) return noopSubscribe()
      return subscribeStoreSettingsChanged(activeStore, (event) => {
        if (!pluginId || event.pluginId === pluginId) {
          onStoreChange()
        }
      })
    },
    [activeStore, pluginId]
  )

  const getSnapshot = useCallback((): number => {
    if (!activeStore) return 0
    if (!pluginId) return activeStore.settings.allRevision
    return activeStore.settings.byPlugin.get(pluginId) ?? 0
  }, [activeStore, pluginId])

  return useSyncExternalStore(subscribe, getSnapshot, getZeroRevision)
}

function getEmptyRevisionSignature(): string {
  return ""
}

export function usePluginSettingsRevisions(
  pluginIds: readonly string[],
  enabled = true
): string {
  const hostSnapshot = useHostSnapshot(enabled && pluginIds.length > 0)
  const activeStore =
    enabled && pluginIds.length > 0 && hostSnapshot.transport
      ? getOrCreateTransportStore(
          hostSnapshot.transport,
          hostSnapshot.generation
        )
      : null

  const normalizedKey = useMemo(() => {
    if (!enabled || pluginIds.length === 0) return ""
    return [...new Set(pluginIds)].sort().join("\0")
  }, [enabled, pluginIds])

  const normalizedIds = useMemo(
    () => (normalizedKey ? normalizedKey.split("\0") : []),
    [normalizedKey]
  )

  const subscribe = useCallback(
    (onStoreChange: () => void) => {
      if (!activeStore || normalizedIds.length === 0) return noopSubscribe()
      const watched = new Set(normalizedIds)
      return subscribeStoreSettingsChanged(activeStore, (event) => {
        if (watched.has(event.pluginId)) {
          onStoreChange()
        }
      })
    },
    [activeStore, normalizedIds]
  )

  const getSnapshot = useCallback((): string => {
    if (!activeStore || normalizedIds.length === 0) return ""
    return normalizedIds
      .map((id) => `${id}=${activeStore.settings.byPlugin.get(id) ?? 0}`)
      .join(",")
  }, [activeStore, normalizedIds])

  return useSyncExternalStore(subscribe, getSnapshot, getEmptyRevisionSignature)
}

export function useHostPlugins(enabled = true) {
  const hostSnapshot = useHostSnapshot(enabled)
  const transport = enabled ? hostSnapshot.transport : null
  return useTransportResource<InstalledPlugin[], unknown>(
    transport,
    hostSnapshot.generation,
    enabled,
    CATALOG_RESOURCE_KEY,
    CATALOG_CHANGED,
    loadCatalog
  )
}

export function usePluginActivity(pluginId: string, folderId: number) {
  const hostSnapshot = useHostSnapshot()
  const load = useCallback(
    (host: Transport) =>
      host.call<PluginTurn[]>("host_plugins_activity", { pluginId, folderId }),
    [pluginId, folderId]
  )
  const matches = useCallback(
    (folder: number) => folder === folderId,
    [folderId]
  )
  return useTransportResource<PluginTurn[], number>(
    hostSnapshot.transport,
    hostSnapshot.generation,
    true,
    `activity:${pluginId}:${folderId}`,
    ACTIVITY_CHANGED,
    load,
    matches
  )
}

export function usePluginPanelText(
  pluginId: string,
  method: string,
  folderId: number
) {
  const hostSnapshot = useHostSnapshot()
  const load = useCallback(
    async (host: Transport) => {
      const value = await host.call<unknown>("host_plugins_call", {
        pluginId,
        method,
        folderId,
        input: { folderId },
      })
      if (typeof value !== "string") {
        throw new Error("Expected plugin panel text")
      }
      return value
    },
    [pluginId, method, folderId]
  )
  return useTransportResource<string, unknown>(
    hostSnapshot.transport,
    hostSnapshot.generation,
    true,
    `panel-text:${pluginId}:${method}:${folderId}`,
    CATALOG_CHANGED,
    load
  )
}

export function usePluginClientHtml(
  pluginId: string,
  enabled = true,
  activationKey?: string | number | null
) {
  const hostSnapshot = useHostSnapshot(enabled)
  const transport = enabled ? hostSnapshot.transport : null
  const load = useCallback(
    (host: Transport) =>
      host.call<string>("host_plugins_client_html", { pluginId }),
    [pluginId]
  )
  const resolvedKey =
    typeof activationKey === "number" && Number.isSafeInteger(activationKey)
      ? `gen:${activationKey}`
      : typeof activationKey === "string" && activationKey.length > 0
        ? activationKey
        : undefined
  const key = resolvedKey
    ? `client-html:${pluginId}:${resolvedKey}`
    : `client-html:${pluginId}`
  return useTransportResource<string, unknown>(
    transport,
    hostSnapshot.generation,
    enabled,
    key,
    CATALOG_CHANGED,
    load
  )
}
