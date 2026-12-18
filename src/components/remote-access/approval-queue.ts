"use client"

/**
 * The pairing approvals this window puts in front of the person, shared by
 * the two places that can show them: the global approval dialog
 * (`approval-host.tsx`) and the "Add device" dialog, which answers a request
 * inline while it is open on the relay tab. Only one of them shows a request
 * at a time: while an inline surface is registered, the global dialog stays
 * away (other windows keep theirs; an answer resolves the request there too).
 */

import { useEffect, useMemo, useRef, useSyncExternalStore } from "react"

import type { RelayApprovalRequest } from "@/lib/remote-access/types"
import { useRelayApprovals } from "@/lib/remote-access/use-remote-access"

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

let inlineSurfaces = 0
const inlineSignal = createSignal()

/** Registers an inline approval surface while `active`: the global dialog in
 *  this window stands back meanwhile. */
export function useInlineApprovalSurface(active: boolean): void {
  useEffect(() => {
    if (!active) return
    inlineSurfaces += 1
    inlineSignal.notify()
    return () => {
      inlineSurfaces -= 1
      inlineSignal.notify()
    }
  }, [active])
}

/** Whether some inline surface in this window shows approvals now. */
export function useInlineApprovalSurfaceOpen(): boolean {
  return useSyncExternalStore(
    inlineSignal.subscribe,
    () => inlineSurfaces > 0,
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
  /** Requests to show, oldest first. */
  queue: RelayApprovalRequest[]
  /** The answer went through: hide it everywhere in this window. */
  markAnswered: (id: string) => void
  /** The person went to the device list to make room: set the request aside
   *  (in every window) until a relay has room for it. */
  setAside: (id: string) => void
}

export function useApprovalQueue(): ApprovalQueue {
  const requests = useRelayApprovals()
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

  const queue = requests.filter(
    (r) => !answered.has(r.id) && !(r.noCapacity && setAside.has(r.id))
  )
  return { queue, markAnswered, setAside: setRequestAside }
}
