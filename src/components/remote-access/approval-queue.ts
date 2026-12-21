"use client"

/**
 * The pairing approvals this window puts in front of the person, shared by
 * the two places that can show them: the global approval dialog
 * (`approval-host.tsx`) and the "Add device" dialog, which answers requests
 * inline while it is open: a relay device's while it shows the relay tab, a
 * device that scanned the direct-access code always. Only one of them shows
 * a request at a time: while an inline surface for its kind is registered,
 * the global dialog leaves it be (other windows keep theirs; an answer
 * resolves the request there too).
 *
 * Two kinds of request: a device pairing through a relay (with a code to
 * compare) and one that scanned the direct-access code (no code: it is on
 * the same network and presented the one-time code from the QR).
 */

import { useEffect, useMemo, useRef, useSyncExternalStore } from "react"

import type {
  DirectApprovalRequest,
  RelayApprovalRequest,
} from "@/lib/remote-access/types"
import {
  useDirectApprovals,
  useRelayApprovals,
} from "@/lib/remote-access/use-remote-access"

export type ApprovalKind = "relay" | "direct"

/** A request either way in, told apart by `kind`. */
export type PendingApproval =
  | (RelayApprovalRequest & { kind: "relay" })
  | (DirectApprovalRequest & { kind: "direct" })

function createSignal() {
  const listeners = new Set<() => void>()
  return {
    subscribe(listener: () => void): () => void {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    notify(): void {
      for (const listener of listeners) listener()
    },
  }
}

// ── Inline surfaces ─────────────────────────────────────────────────────

const inlineSurfaces: Record<ApprovalKind, number> = { relay: 0, direct: 0 }
const inlineSignal = createSignal()

/** Registers an inline surface for `kind`'s requests while `active`: the
 *  global dialog in this window leaves them be meanwhile. */
export function useInlineApprovalSurface(
  kind: ApprovalKind,
  active: boolean
): void {
  useEffect(() => {
    if (!active) return
    inlineSurfaces[kind] += 1
    inlineSignal.notify()
    return () => {
      inlineSurfaces[kind] -= 1
      inlineSignal.notify()
    }
  }, [kind, active])
}

/** Whether some inline surface in this window shows `kind`'s requests now. */
export function useInlineApprovalSurfaceOpen(kind: ApprovalKind): boolean {
  return useSyncExternalStore(
    inlineSignal.subscribe,
    () => inlineSurfaces[kind] > 0,
    () => false
  )
}

// ── Answered here ───────────────────────────────────────────────────────

/** Requests answered in this window: hidden at once on every surface, before
 *  the backend's resolution arrives. (A handful of ids a session.) */
const answered = new Set<string>()
let answeredVersion = 0
const answeredSignal = createSignal()

/** Forgets every answer (tests only: the set lives as long as the module). */
export function resetAnsweredApprovals(): void {
  answered.clear()
  answeredVersion += 1
  answeredSignal.notify()
}

function markAnswered(id: string): void {
  if (answered.has(id)) return
  answered.add(id)
  answeredVersion += 1
  answeredSignal.notify()
}

// ── Set aside ───────────────────────────────────────────────────────────

/**
 * The requests set aside while the person makes room in the device list
 * (the dialog would block it), shared by every window of the app: "Manage
 * devices" opens the Settings window, whose own queue must not put the
 * request back in front of the list. A JSON array of request ids.
 */
export const SET_ASIDE_KEY = "codeg:relay-approvals-set-aside"
/** Plenty for the requests pending at once; bounds what a crash leaves. */
const MAX_SET_ASIDE = 32

const setAsideSignal = createSignal()
/** Stands in for storage this window cannot write (or read). */
let setAsideFallback: string | null = null

function setAsideRaw(): string {
  if (setAsideFallback !== null) return setAsideFallback
  try {
    return window.localStorage.getItem(SET_ASIDE_KEY) ?? ""
  } catch {
    return ""
  }
}

function parseSetAside(raw: string): string[] {
  try {
    const value: unknown = JSON.parse(raw || "[]")
    return Array.isArray(value)
      ? value.filter((id): id is string => typeof id === "string")
      : []
  } catch {
    return []
  }
}

function writeSetAside(ids: string[]): void {
  const raw = ids.length ? JSON.stringify(ids.slice(-MAX_SET_ASIDE)) : ""
  try {
    if (raw) window.localStorage.setItem(SET_ASIDE_KEY, raw)
    else window.localStorage.removeItem(SET_ASIDE_KEY)
    setAsideFallback = null
  } catch {
    setAsideFallback = raw
  }
  setAsideSignal.notify()
}

function setRequestAside(id: string): void {
  writeSetAside([
    ...parseSetAside(setAsideRaw()).filter((other) => other !== id),
    id,
  ])
}

function subscribeSetAside(onChange: () => void): () => void {
  const off = setAsideSignal.subscribe(onChange)
  // Another window wrote it.
  const onStorage = (e: StorageEvent) => {
    if (e.key === SET_ASIDE_KEY || e.key === null) onChange()
  }
  window.addEventListener("storage", onStorage)
  return () => {
    off()
    window.removeEventListener("storage", onStorage)
  }
}

// ── The queue ───────────────────────────────────────────────────────────

export interface ApprovalQueue {
  /** Requests to show, both kinds, the first to expire first. */
  queue: PendingApproval[]
  /** The answer went through: hide it everywhere in this window. */
  markAnswered: (id: string) => void
  /** The person went to the device list to make room: set the request aside
   *  (in every window) until a relay has room for it. */
  setAside: (id: string) => void
}

export function useApprovalQueue(): ApprovalQueue {
  const requests = useRelayApprovals()
  const direct = useDirectApprovals()
  // Re-renders when a request is answered here (read below, from the set).
  useSyncExternalStore(
    answeredSignal.subscribe,
    () => answeredVersion,
    () => 0
  )
  /** Set aside (see `SET_ASIDE_KEY`). Back as soon as a relay has room for
   *  the device. */
  const setAsideJson = useSyncExternalStore(
    subscribeSetAside,
    setAsideRaw,
    () => ""
  )
  const setAside = useMemo(
    () => new Set(parseSetAside(setAsideJson)),
    [setAsideJson]
  )
  /** Requests this window has seen pending: once one is gone, it no longer
   *  needs setting aside. (One not seen yet may just not be read yet.) */
  const seenRef = useRef(new Set<string>())
  useEffect(() => {
    const pending = new Set(requests.map((r) => r.id))
    for (const id of pending) seenRef.current.add(id)
    const stored = parseSetAside(setAsideRaw())
    const kept = stored.filter(
      (id) => pending.has(id) || !seenRef.current.has(id)
    )
    if (kept.length !== stored.length) writeSetAside(kept)
  }, [requests])

  const queue: PendingApproval[] = [
    ...requests
      .filter((r) => !(r.noCapacity && setAside.has(r.id)))
      .map((r) => ({ ...r, kind: "relay" as const })),
    ...direct.map((r) => ({ ...r, kind: "direct" as const })),
  ]
    .filter((r) => !answered.has(r.id))
    .sort((a, b) => a.expiresAt - b.expiresAt)
  return { queue, markAnswered, setAside: setRequestAside }
}
