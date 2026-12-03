"use client"

import { useCallback, useMemo, useSyncExternalStore } from "react"
import type { Transport } from "@/lib/transport"
import { getHostGeneration, useHostSnapshot } from "./transport-scope"
import type { InstalledPlugin, PluginTurn } from "./types"

const CATALOG_CHANGED = "host-plugins://changed"
const ACTIVITY_CHANGED = "host-plugins://activity"
const CATALOG_RESOURCE_KEY = "catalog"

export interface ResourceSnapshot<T> {
  data?: T
  error?: unknown
}

const EMPTY_SNAPSHOT: ResourceSnapshot<never> = Object.freeze({})

interface EventChannel {
  handlers: Set<(payload: unknown) => void>
  unsubscribe: (() => void) | null
  token: number
}

interface ResourceEntry<T = unknown, E = unknown> {
  key: string
  event: string
  load: (transport: Transport) => Promise<T>
  matches?: (payload: E) => boolean
  snapshot: ResourceSnapshot<T>
  listeners: Set<() => void>
  inFlight: Promise<void> | null
  pendingRefresh: boolean
  hasAttempted: boolean
  requestSeq: number
  eventHandler: ((payload: unknown) => void) | null
  reconnectHandler: (() => void) | null
}

interface TransportStore {
  transport: Transport
  generation: number
  resources: Map<string, ResourceEntry>
  eventChannels: Map<string, EventChannel>
  reconnectHandlers: Set<() => void>
  unsubReconnect: (() => void) | null
}

const transportStores = new WeakMap<Transport, TransportStore>()

function createTransportStore(
  transport: Transport,
  generation: number
): TransportStore {
  return {
    transport,
    generation,
    resources: new Map(),
    eventChannels: new Map(),
    reconnectHandlers: new Set(),
    unsubReconnect: null,
  }
}

function teardownTransportStore(store: TransportStore) {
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

function triggerFetch<T, E>(store: TransportStore, entry: ResourceEntry<T, E>) {
  if (typeof store.transport.call !== "function") return
  if (entry.inFlight) {
    entry.pendingRefresh = true
    return
  }
  entry.hasAttempted = true
  const seq = ++entry.requestSeq
  const promise = Promise.resolve()
    .then(() => entry.load(store.transport))
    .then(
      (data) => {
        if (
          transportStores.get(store.transport) === store &&
          entry.requestSeq === seq
        ) {
          entry.snapshot = { data }
          notifyEntry(entry)
        }
      },
      (error: unknown) => {
        if (
          transportStores.get(store.transport) === store &&
          entry.requestSeq === seq
        ) {
          entry.snapshot = { error }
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
        entry.pendingRefresh = false
        triggerFetch(store, entry)
      }
    })
  entry.inFlight = promise
}

function attachEventHandler(
  store: TransportStore,
  event: string,
  handler: (payload: unknown) => void,
  onSubscribed: () => void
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
            onSubscribed()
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
  matches?: (payload: E) => boolean
): ResourceEntry<T, E> {
  const existing = store.resources.get(key) as ResourceEntry<T, E> | undefined
  if (existing) {
    existing.load = load
    existing.matches = matches
    return existing
  }
  const created: ResourceEntry<T, E> = {
    key,
    event,
    load,
    matches,
    snapshot: EMPTY_SNAPSHOT as ResourceSnapshot<T>,
    listeners: new Set(),
    inFlight: null,
    pendingRefresh: false,
    hasAttempted: false,
    requestSeq: 0,
    eventHandler: null,
    reconnectHandler: null,
  }
  store.resources.set(key, created as ResourceEntry)
  return created
}

function subscribeResource<T, E>(
  store: TransportStore,
  entry: ResourceEntry<T, E>,
  listener: () => void
): () => void {
  const wasEmpty = entry.listeners.size === 0
  entry.listeners.add(listener)

  let detachEvent: (() => void) | null = null
  let detachReconnect: (() => void) | null = null

  if (wasEmpty) {
    const onEvent = (payload: unknown) => {
      if (!entry.matches || entry.matches(payload as E)) {
        triggerFetch(store, entry)
      }
    }
    const onReconnect = () => {
      triggerFetch(store, entry)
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

    if (!entry.hasAttempted) {
      triggerFetch(store, entry)
    }
  }

  // Store detach closures on the entry when first activated so the last
  // subscriber to leave tears them down cleanly.
  const entryDetach = entry as ResourceEntry<T, E> & {
    _detachEvent?: (() => void) | null
    _detachReconnect?: (() => void) | null
  }
  if (wasEmpty) {
    entryDetach._detachEvent = detachEvent
    entryDetach._detachReconnect = detachReconnect
  }

  return () => {
    entry.listeners.delete(listener)
    if (entry.listeners.size === 0) {
      entryDetach._detachEvent?.()
      entryDetach._detachEvent = null
      entryDetach._detachReconnect?.()
      entryDetach._detachReconnect = null
      entry.eventHandler = null
      entry.reconnectHandler = null
      entry.hasAttempted = false
      entry.pendingRefresh = false
    }
  }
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

function useTransportResource<T, E>(
  transport: Transport | null,
  generation: number,
  enabled: boolean,
  key: string,
  event: string,
  load: (transport: Transport) => Promise<T>,
  matches?: (payload: E) => boolean
) {
  const activeStore =
    enabled && transport
      ? getOrCreateTransportStore(transport, generation)
      : null
  const entry = activeStore
    ? getOrCreateResourceEntry(activeStore, key, event, load, matches)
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
    triggerFetch(activeStore, entry)
  }, [activeStore, entry])

  return useMemo(
    () => ({
      data: snapshot.data,
      error: snapshot.error,
      refresh,
      transport: enabled ? transport : null,
      hostGeneration: generation,
    }),
    [snapshot.data, snapshot.error, refresh, enabled, transport, generation]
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
  entry.snapshot = { data }
  entry.hasAttempted = true
  entry.pendingRefresh = false
  notifyEntry(entry)
}

export function invalidateHostPluginsCache(
  transport: Transport,
  generation?: number
): void {
  const store = transportStores.get(transport)
  if (!store) return
  if (generation !== undefined && store.generation !== generation) return
  const entry = store.resources.get(CATALOG_RESOURCE_KEY)
  if (!entry) return
  if (entry.listeners.size > 0) {
    triggerFetch(store, entry)
  } else {
    entry.hasAttempted = false
    entry.snapshot = EMPTY_SNAPSHOT
  }
}

export function useHostPlugins(enabled = true) {
  const hostSnapshot = useHostSnapshot()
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
