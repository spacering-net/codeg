"use client"

import { useSyncExternalStore } from "react"
import * as transportModule from "@/lib/transport"
import { getTransport, type Transport } from "@/lib/transport"
import type { BoundHostTarget, PluginHostScope } from "./types"

interface HostSnapshot {
  scope: PluginHostScope
  transport: Transport | null
  generation: number
  boundTarget: BoundHostTarget | null
}

const SERVER_SCOPE: PluginHostScope = {
  scopeKey: "local",
  transportReady: true,
}

const SERVER_SNAPSHOT: HostSnapshot = {
  scope: SERVER_SCOPE,
  transport: null,
  generation: 0,
  boundTarget: null,
}

const listeners = new Set<() => void>()
let activeUnsub: (() => void) | null = null
let passiveUnsub: (() => void) | null = null
let hostGeneration = 0
let cachedSnapshot: HostSnapshot | null = null
let cachedScopeKey: string | null = null
let cachedScope: PluginHostScope = SERVER_SCOPE
let cachedDisabledSnapshot: HostSnapshot = SERVER_SNAPSHOT

function safeGetTransport(): Transport | null {
  if (typeof window === "undefined") return null
  try {
    return getTransport()
  } catch {
    return null
  }
}

function readActiveRemoteConnectionId(): number | null {
  try {
    const getter = (
      transportModule as {
        getActiveRemoteConnectionId?: () => number | null
      }
    ).getActiveRemoteConnectionId
    return typeof getter === "function" ? getter() : null
  } catch {
    return null
  }
}

export function resolvePluginHostScope(
  search: string,
  activeRemoteId: number | null
): PluginHostScope {
  const params = new URLSearchParams(search)
  const rawRemoteId = params.get("remoteConnectionId")
  if (rawRemoteId !== null && rawRemoteId.trim() !== "") {
    const parsed = Number(rawRemoteId)
    if (!Number.isFinite(parsed)) {
      return {
        scopeKey: `remote:${rawRemoteId.trim()}`,
        transportReady: false,
      }
    }
    return {
      scopeKey: `remote:${parsed}`,
      transportReady: activeRemoteId === parsed,
    }
  }
  if (activeRemoteId !== null && Number.isFinite(activeRemoteId)) {
    return {
      scopeKey: `remote:${activeRemoteId}`,
      transportReady: true,
    }
  }
  return {
    scopeKey: "local",
    transportReady: true,
  }
}

function readLiveParts(): {
  scope: PluginHostScope
  transport: Transport | null
} {
  if (typeof window === "undefined") {
    return { scope: SERVER_SCOPE, transport: null }
  }
  const scope = resolvePluginHostScope(
    window.location.search,
    readActiveRemoteConnectionId()
  )
  const transport = scope.transportReady ? safeGetTransport() : null
  return { scope, transport }
}

function buildSnapshot(
  scope: PluginHostScope,
  transport: Transport | null,
  generation: number
): HostSnapshot {
  return {
    scope,
    transport,
    generation,
    boundTarget: transport ? { transport, generation } : null,
  }
}

function syncObservedHost(forceBump: boolean): boolean {
  const { scope, transport } = readLiveParts()
  if (!cachedSnapshot) {
    if (forceBump) {
      hostGeneration += 1
    }
    cachedSnapshot = buildSnapshot(scope, transport, hostGeneration)
    return forceBump
  }
  const changed =
    forceBump ||
    cachedSnapshot.scope.scopeKey !== scope.scopeKey ||
    cachedSnapshot.scope.transportReady !== scope.transportReady ||
    cachedSnapshot.transport !== transport
  if (changed) {
    hostGeneration += 1
    cachedSnapshot = buildSnapshot(scope, transport, hostGeneration)
  }
  return changed
}

function notifyListeners() {
  for (const listener of [...listeners]) {
    try {
      listener()
    } catch {
      // Keep notifying remaining listeners.
    }
  }
}

function handleTransportSwap() {
  syncObservedHost(true)
  notifyListeners()
}

function handlePopState() {
  if (syncObservedHost(false)) {
    notifyListeners()
  }
}

function readOptionalTransportSubscribe():
  | ((listener: () => void) => () => void)
  | null {
  try {
    const fn = (
      transportModule as {
        onActiveTransportChange?: (listener: () => void) => () => void
      }
    ).onActiveTransportChange
    if (typeof fn === "function") return fn
  } catch {
    // Mock may only expose subscribeTransportChange.
  }
  try {
    const fn = (
      transportModule as {
        subscribeTransportChange?: (listener: () => void) => () => void
      }
    ).subscribeTransportChange
    if (typeof fn === "function") return fn
  } catch {
    // Partial mock in unit tests without transport change subscription.
  }
  return null
}

function attachTransportSource(
  onTransportSwap: () => void,
  onPopState: () => void
): () => void {
  let unsubTransport = () => {}
  const subscribe = readOptionalTransportSubscribe()
  if (subscribe) {
    try {
      unsubTransport = subscribe(onTransportSwap)
    } catch {
      // Partial mock failed to subscribe.
    }
  }
  if (typeof window !== "undefined") {
    window.addEventListener("popstate", onPopState)
  }
  return () => {
    unsubTransport()
    if (typeof window !== "undefined") {
      window.removeEventListener("popstate", onPopState)
    }
  }
}

export function subscribeHostTransportChange(
  onStoreChange: () => void
): () => void {
  listeners.add(onStoreChange)
  if (!activeUnsub) {
    passiveUnsub?.()
    passiveUnsub = null
    // Seed snapshot before attaching so subsequent transport swaps bump cleanly.
    syncObservedHost(false)
    activeUnsub = attachTransportSource(handleTransportSwap, handlePopState)
  }
  return () => {
    listeners.delete(onStoreChange)
    if (listeners.size === 0 && activeUnsub) {
      activeUnsub()
      activeUnsub = null
    }
  }
}

export function getCurrentHostSnapshot(): HostSnapshot {
  if (typeof window === "undefined") return SERVER_SNAPSHOT
  syncObservedHost(false)
  return cachedSnapshot ?? SERVER_SNAPSHOT
}

export function getHostGeneration(): number {
  return getCurrentHostSnapshot().generation
}

/**
 * Capture the current ready `(transport, generation)` pair for binding an
 * asynchronous or imperative management action to the initiating host.
 */
export function getReadyHostTarget(): BoundHostTarget | null {
  if (typeof window === "undefined") return null
  if (listeners.size === 0) {
    passiveUnsub?.()
    passiveUnsub = attachTransportSource(handleTransportSwap, handlePopState)
  }
  return getCurrentHostSnapshot().boundTarget
}

export function isBoundHostCurrent(
  target: BoundHostTarget | null | undefined
): boolean {
  if (!target) return false
  const current = getCurrentHostSnapshot()
  return (
    current.scope.transportReady &&
    current.transport !== null &&
    current.transport === target.transport &&
    current.generation === target.generation
  )
}

export function isCurrentReadyHostTransport(
  transport: Transport | null
): boolean {
  if (!transport) return false
  const current = getCurrentHostSnapshot()
  return current.scope.transportReady && current.transport === transport
}

function getClientHostSnapshot(): HostSnapshot {
  return getCurrentHostSnapshot()
}

function getClientScopeSnapshot(): PluginHostScope {
  if (typeof window === "undefined") return SERVER_SCOPE
  const search = window.location.search
  const remoteId = readActiveRemoteConnectionId()
  const key = `${search}::${remoteId ?? "local"}`
  if (cachedScopeKey !== key) {
    cachedScopeKey = key
    cachedScope = resolvePluginHostScope(search, remoteId)
  }
  return cachedScope
}

function getServerScopeSnapshot(): PluginHostScope {
  return SERVER_SCOPE
}

function getDisabledHostSnapshot(): HostSnapshot {
  if (typeof window === "undefined") return SERVER_SNAPSHOT
  const scope = getClientScopeSnapshot()
  if (
    cachedDisabledSnapshot.scope !== scope ||
    cachedDisabledSnapshot.generation !== hostGeneration
  ) {
    cachedDisabledSnapshot = buildSnapshot(scope, null, hostGeneration)
  }
  return cachedDisabledSnapshot
}

function getServerHostSnapshot(): HostSnapshot {
  return SERVER_SNAPSHOT
}

export function useHostSnapshot(enabled = true): HostSnapshot {
  return useSyncExternalStore(
    subscribeHostTransportChange,
    enabled ? getClientHostSnapshot : getDisabledHostSnapshot,
    getServerHostSnapshot
  )
}

export function usePluginHostScope(): PluginHostScope {
  return useSyncExternalStore(
    subscribeHostTransportChange,
    getClientScopeSnapshot,
    getServerScopeSnapshot
  )
}

export function useReadyHostTransport(enabled = true): Transport | null {
  const snapshot = useHostSnapshot(enabled)
  return enabled ? snapshot.transport : null
}

export function useHostGeneration(): number {
  return useHostSnapshot(false).generation
}

export function useReadyHostTarget(enabled = true): BoundHostTarget | null {
  const snapshot = useHostSnapshot(enabled)
  return enabled ? snapshot.boundTarget : null
}

/**
 * Test-only: reset module-level host generation & cached snapshot between tests.
 * @internal
 */
export function __resetHostScopeForTests(): void {
  if (process.env.NODE_ENV !== "test") return
  activeUnsub?.()
  activeUnsub = null
  passiveUnsub?.()
  passiveUnsub = null
  listeners.clear()
  hostGeneration = 0
  cachedSnapshot = null
  cachedScopeKey = null
  cachedScope = SERVER_SCOPE
  cachedDisabledSnapshot = SERVER_SNAPSHOT
}
