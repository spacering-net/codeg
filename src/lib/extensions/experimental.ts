"use client"

/**
 * The "Experimental: Extensions" switch, as this window knows it
 * (`contract-draft/switch.md`, plan deltas D49). The backend reads it as on
 * unless the user turned it off. This window counts extensions as off until
 * the stored value has been read, and whenever it cannot be read (an older
 * backend without the command), so no extension UI renders and no
 * `extensions_*` request goes out before the backend has said yes.
 *
 * The value lives in the backend's database. One read per window, then the
 * backend's `experimental-settings://changed` broadcast keeps every window in
 * step (the settings page is another window); a reconnect reads again because
 * the broadcaster drops events while a web client is away. Same shape as
 * `use-feedback-enabled.ts`, including its rule that a save or a broadcast is
 * newer than any read still in flight.
 *
 * Never reads at import time: the first mounted hook starts the read, so a
 * remote window reads its remote backend, not the local one.
 */

import { useEffect, useSyncExternalStore } from "react"

import { onTransportReconnect } from "@/lib/platform"
import { registerBackendScopedStoreReset } from "@/stores/backend-scoped-store-reset"

import {
  getExperimentalSettings,
  onExperimentalSettingsChanged,
  setExperimentalFeature,
  type ExperimentalSettings,
} from "./api"

let cached: boolean | null = null
let inflight: Promise<void> | null = null
/** Bumped by every save and broadcast: a read started before one of them
 *  is older than the value it would overwrite. */
let writeGeneration = 0
let readsStarted = 0
let newestReadCommitted = 0
let wired = false
let unwire: (() => void) | null = null
const listeners = new Set<() => void>()

function emit(): void {
  for (const listener of [...listeners]) listener()
}

function apply(enabled: boolean): void {
  writeGeneration += 1
  if (cached === enabled) return
  cached = enabled
  emit()
}

function beginRead(): (value: boolean) => void {
  const read = ++readsStarted
  const generation = writeGeneration
  return (value) => {
    if (generation !== writeGeneration || read < newestReadCommitted) return
    newestReadCommitted = read
    if (cached === value) return
    cached = value
    emit()
  }
}

function readStored(): Promise<void> {
  const commit = beginRead()
  return getExperimentalSettings()
    .then((settings) => commit(settings.extensions === true))
    .catch((error: unknown) => {
      console.error("[Extensions] read experimental settings failed:", error)
      commit(false)
    })
}

function ensureLoaded(): void {
  if (cached !== null || inflight) return
  inflight = readStored().finally(() => {
    inflight = null
  })
}

/** Follow the backend's broadcast and re-read on reconnect, once per window. */
function ensureWired(): void {
  if (wired) return
  wired = true
  let disposed = false
  let unsubscribe: (() => void) | null = null
  try {
    onExperimentalSettingsChanged((settings: ExperimentalSettings) => {
      apply(settings.extensions === true)
    })
      .then((off) => {
        if (disposed) off()
        else unsubscribe = off
      })
      .catch((error: unknown) => {
        console.error("[Extensions] subscribe failed:", error)
        if (!disposed) wired = false
      })
  } catch (error) {
    console.error("[Extensions] subscribe failed:", error)
    wired = false
    return
  }
  const offReconnect = onTransportReconnect(() => {
    void readStored()
  })
  unwire = () => {
    disposed = true
    unsubscribe?.()
    offReconnect?.()
  }
}

function subscribeStore(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** The switch as of now (`false` until read). Outside React. */
export function getExtensionsEnabled(): boolean {
  return cached ?? false
}

/** Hear every change of {@link getExtensionsEnabled}. Outside React. */
export function subscribeExtensionsEnabled(listener: () => void): () => void {
  ensureWired()
  ensureLoaded()
  return subscribeStore(listener)
}

/**
 * Hear every change of {@link getExtensionsEnabled} and
 * {@link isExtensionsSwitchKnown} without starting a read or wiring the
 * broadcast: for code outside the remote-connection gate, which must not
 * talk to the backend itself. The value moves when an in-gate reader
 * (ExtensionsSync, the settings switch) reads, saves or hears a broadcast.
 */
export function watchExtensionsEnabled(listener: () => void): () => void {
  return subscribeStore(listener)
}

/**
 * Whether extensions are on in this window's backend. `false` until the
 * stored value has been read.
 */
export function useExtensionsEnabled(): boolean {
  const enabled = useSyncExternalStore(
    subscribeStore,
    getExtensionsEnabled,
    () => false
  )
  useEffect(() => {
    ensureWired()
    ensureLoaded()
  }, [])
  return enabled
}

/** Whether the stored value has been read in this window. */
export function isExtensionsSwitchKnown(): boolean {
  return cached !== null
}

/** The switch and whether it has been read yet (a control showing it stays
 *  inert until then, so it never writes the default over a stored value). */
export interface ExtensionsSwitchState {
  enabled: boolean
  known: boolean
}

/** {@link useExtensionsEnabled} plus whether the value is known yet. */
export function useExtensionsSwitch(): ExtensionsSwitchState {
  const enabled = useSyncExternalStore(
    subscribeStore,
    getExtensionsEnabled,
    () => false
  )
  const known = useSyncExternalStore(
    subscribeStore,
    isExtensionsSwitchKnown,
    () => false
  )
  useEffect(() => {
    ensureWired()
    ensureLoaded()
  }, [])
  return { enabled, known }
}

/**
 * Seed the value after a save in this window (authoritative over any read
 * in flight); other windows follow the backend's broadcast.
 */
export function primeExtensionsEnabled(enabled: boolean): void {
  ensureWired()
  apply(enabled)
}

/**
 * Turn the switch on or off on the backend. Answers the stored value and
 * primes this window with it.
 */
export async function saveExtensionsEnabled(
  enabled: boolean
): Promise<boolean> {
  const settings = await setExperimentalFeature("extensions", enabled)
  const stored = settings.extensions === true
  primeExtensionsEnabled(stored)
  return stored
}

/** Forget everything read (backend switch, tests). */
export function resetExtensionsEnabled(): void {
  unwire?.()
  unwire = null
  wired = false
  cached = null
  inflight = null
  writeGeneration += 1
  readsStarted = 0
  newestReadCommitted = 0
  emit()
}

registerBackendScopedStoreReset(resetExtensionsEnabled)
