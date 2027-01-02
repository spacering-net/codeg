"use client"

/**
 * What every agent can run on (its sources), read once and shared by the whole
 * window: one list and one set of listeners however many settings, menus and
 * forms read it. The list stays once the last reader unmounts, and the next
 * one to mount reads it again, showing the held one meanwhile.
 *
 * A changed kind is read again by itself; everything after the transport
 * reconnects, when the agents change and when the window gets the focus. The
 * focus comes again and again: for it alone, not sooner after the last time
 * than `FOCUS_READ_EVERY_MS`.
 */

import { useEffect, useMemo } from "react"
import { create } from "zustand"

import type { KindSources } from "@/lib/agent-contract"
import {
  listSources,
  SOURCES_CHANGED_EVENT,
  type SourcesChangedPayload,
} from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { UnsubscribeFn } from "@/lib/transport/types"
import type { AgentType } from "@/lib/types"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"

const AGENTS_UPDATED_EVENT = "app://acp-agents-updated"

const FOCUS_READ_EVERY_MS = 10_000

interface SourcesStore {
  /** Every kind's, in the agents' order; `null` until first read. */
  kinds: KindSources[] | null
  /** Why the last read of them all failed; the held list stays. */
  error: string | null
}

export const useSourcesStore = create<SourcesStore>(() => ({
  kinds: null,
  error: null,
}))

// Reads are numbered as they are sent, and an answer never replaces a newer
// one: of everything, or of the one kind.
let issued = 0
let wholeApplied = 0
/** The latest answer of each kind read by itself; `null`: it has none. */
const single = new Map<
  AgentType,
  { request: number; value: KindSources | null }
>()

function applyWhole(request: number, list: KindSources[]): void {
  if (request < wholeApplied) return
  wholeApplied = request
  const kinds: KindSources[] = []
  for (const read of list) {
    const newer = single.get(read.kind)
    if (newer && newer.request > request) {
      if (newer.value) kinds.push(newer.value)
      continue
    }
    single.delete(read.kind)
    kinds.push(read)
  }
  useSourcesStore.setState({ kinds, error: null })
}

function applyKind(
  request: number,
  kind: AgentType,
  value: KindSources | null
): void {
  if (request < wholeApplied) return
  if (request < (single.get(kind)?.request ?? 0)) return
  single.set(kind, { request, value })
  useSourcesStore.setState((state) => {
    // Kept for when the whole list arrives.
    if (state.kinds === null) return state
    const held = state.kinds.some((entry) => entry.kind === kind)
    if (value === null) {
      return held
        ? { kinds: state.kinds.filter((entry) => entry.kind !== kind) }
        : state
    }
    return {
      kinds: held
        ? state.kinds.map((entry) => (entry.kind === kind ? value : entry))
        : [...state.kinds, value],
    }
  })
}

/** When every agent's were asked for last. */
let wholeAskedAt = -Infinity
/** Reads them for a focus that came too soon after that. */
let focusRead: ReturnType<typeof setTimeout> | null = null

function dropFocusRead(): void {
  if (focusRead !== null) clearTimeout(focusRead)
  focusRead = null
}

/**
 * Reads the sources again: `kind`'s, or every agent's. Resolves when done; a
 * failure keeps the list there is.
 */
export async function refreshSources(kind?: AgentType): Promise<void> {
  issued += 1
  const request = issued
  if (kind === undefined) {
    dropFocusRead()
    wholeAskedAt = Date.now()
  }
  try {
    const list = await listSources(kind)
    if (kind === undefined) applyWhole(request, list)
    else {
      const value = list.find((entry) => entry.kind === kind) ?? null
      applyKind(request, kind, value)
    }
  } catch (error) {
    if (kind === undefined && request >= wholeApplied) {
      useSourcesStore.setState({ error: toErrorMessage(error) })
    }
  }
}

let refCount = 0
let disposers: Array<() => void> = []

function listen<T>(event: string, handler: (payload: T) => void): void {
  let unsubscribe: UnsubscribeFn | null = null
  let disposed = false
  try {
    void subscribe<T>(event, handler).then(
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
    unsubscribe?.()
  })
}

function startSharedSubscription(): void {
  const reload = () => {
    if (refCount > 0) void refreshSources()
  }
  // Never a store write inside the effect that mounts the first reader.
  queueMicrotask(reload)

  const onFocus = () => {
    const since = Date.now() - wholeAskedAt
    if (since >= 0 && since < FOCUS_READ_EVERY_MS) {
      focusRead ??= setTimeout(reload, FOCUS_READ_EVERY_MS - since)
    } else reload()
  }
  window.addEventListener("focus", onFocus)
  disposers.push(() => {
    window.removeEventListener("focus", onFocus)
    dropFocusRead()
  })

  listen<unknown>(AGENTS_UPDATED_EVENT, reload)
  listen<SourcesChangedPayload>(SOURCES_CHANGED_EVENT, ({ kind }) => {
    if (refCount > 0) void refreshSources(kind)
  })

  try {
    const offReconnect = onTransportReconnect(reload)
    if (offReconnect) disposers.push(offReconnect)
  } catch {
    // No transport yet: nothing to reconnect.
  }
}

function stopSharedSubscription(): void {
  const running = disposers
  disposers = []
  for (const dispose of running) {
    try {
      dispose()
    } catch {
      // Disposing twice, or the transport gone, is harmless.
    }
  }
}

function acquireSharedSubscription(): () => void {
  refCount += 1
  if (refCount === 1) startSharedSubscription()
  return () => {
    // Never below zero: a test's reset may have counted this one out.
    refCount = Math.max(0, refCount - 1)
    if (refCount === 0) stopSharedSubscription()
  }
}

export interface UseSourcesResult {
  /** Every agent's sources, in the agents' order; `null` until read. */
  kinds: KindSources[] | null
  /** The asked kind's; `null` until read, and for one that isn't listed. */
  current: KindSources | null
  /** Why they couldn't be read; the last list that could stays. */
  error: string | null
  /** Reads them again: the asked kind's, or every agent's. */
  refresh: () => Promise<void>
}

/** What `kind` can run on, or every agent, kept current while mounted. */
export function useSources(kind?: AgentType | null): UseSourcesResult {
  useEffect(() => acquireSharedSubscription(), [])
  const kinds = useSourcesStore((state) => state.kinds)
  const error = useSourcesStore((state) => state.error)
  return useMemo(
    () => ({
      kinds,
      current: kinds?.find((entry) => entry.kind === kind) ?? null,
      error,
      refresh: () => refreshSources(kind ?? undefined),
    }),
    [kinds, error, kind]
  )
}

function reset(): void {
  // What is still on its way was asked of another backend.
  issued += 1
  wholeApplied = issued
  wholeAskedAt = -Infinity
  single.clear()
  useSourcesStore.setState({ kinds: null, error: null })
}

registerBackendScopedStoreReset(reset)

/** Test-only: a cold store and no listeners. */
export function resetSourcesForTest(): void {
  stopSharedSubscription()
  refCount = 0
  reset()
}
