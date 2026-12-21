"use client"

// Live views of remote access for the status bar, the Settings page and the
// global dialogs: relay status, paired devices, direct-access browsers and
// pending pairing approvals.
//
// Each hook subscribes to its broadcasts before the first read, so nothing
// that lands in between is missed; a broadcast that lands while a read is in
// flight makes that read stale, and a fresh one is issued (the same pattern as
// the direct-access status in `use-local-web-server-status.ts`). A window that
// was busy when a broadcast went out heals the next time it comes to the
// front, and a web client also when its socket reconnects (the broadcaster
// drops events while nobody listens).
//
// Only a window that may manage remote access asks anything: the desktop's
// own windows and a browser on codeg-server's direct access. A remote-desktop
// window's calls go to another server, and the app inside the relay Shell is
// a paired device, which the backend refuses these calls from anyway.

import { useCallback, useEffect, useRef, useState } from "react"

import { onTransportReconnect, subscribe } from "@/lib/platform"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"

import {
  getDirectAccessClients,
  getRelayStatus,
  listDirectApprovals,
  listDirectDevices,
  listRelayApprovals,
  listRelayDevices,
} from "./api"
import {
  DIRECT_ACCESS_CLIENTS_CHANGED_EVENT,
  DIRECT_APPROVAL_REQUESTED_EVENT,
  DIRECT_APPROVAL_RESOLVED_EVENT,
  RELAY_APPROVAL_REQUESTED_EVENT,
  RELAY_APPROVAL_RESOLVED_EVENT,
  RELAY_DEVICES_CHANGED_EVENT,
  RELAY_STATUS_CHANGED_EVENT,
  type DirectAccessClients,
  type DirectApprovalRequest,
  type DirectDevice,
  type RelayApprovalRequest,
  type RelayDevice,
  type RelayStatus,
} from "./types"

/** How long the backend keeps an approval request (and a pairing secret)
 *  armed. */
export const REMOTE_ACCESS_REQUEST_TTL_MS = 5 * 60_000

/** Whether this window was opened onto a remote connection: its URL carries
 *  the `remoteConnectionId` that `RemoteConnectionGate` reads. Known from the
 *  first render, before the gate has set the remote transport up (which
 *  takes a read), so a hook that decides once at mount decides right. */
export function isRemoteConnectionWindow(): boolean {
  if (typeof window === "undefined") return false
  try {
    const raw = new URLSearchParams(window.location.search).get(
      "remoteConnectionId"
    )
    // As the gate reads it: anything but a number is a local window.
    return Boolean(raw) && Number.isFinite(Number(raw))
  } catch {
    return false
  }
}

/** Desktop (not remote-desktop) or a codeg-server web client using direct
 *  access; false inside the relay Shell. A remote-desktop window is told
 *  by its URL as well as its transport: the transport is only set once the
 *  connection is read, after this is first asked. */
export function hasRemoteAccessUi(): boolean {
  if (typeof window === "undefined") return false
  if (isReachedThroughRelay()) return false
  if (isRemoteConnectionWindow()) return false
  return isDesktop() ? !isRemoteDesktopMode() : true
}

/**
 * A deadline from the backend's clock, moved onto this one. The desktop
 * shares a clock with its backend, but a browser on codeg-server may not:
 * a deadline already past, or further out than the backend ever sets one,
 * can only be skew, and is read as a fresh full term from now instead. The
 * backend still decides the real expiry (and announces it).
 */
export function toLocalDeadline(
  expiresAt: number,
  now: number,
  ttlMs = REMOTE_ACCESS_REQUEST_TTL_MS
): number {
  const remaining = expiresAt - now
  // A little slack over the term for the time the message spent in flight.
  if (remaining > 0 && remaining <= ttlMs + 30_000) return expiresAt
  return now + ttlMs
}

/**
 * Subscribes to `events` (by name, so a new array each render is fine), then
 * calls `refresh` once — also after a refocus or a transport reconnect.
 */
function useFollow(
  enabled: boolean,
  events: readonly string[],
  onEvent: (event: string, payload: unknown) => void,
  refresh: () => void
) {
  const onEventRef = useRef(onEvent)
  const refreshRef = useRef(refresh)
  useEffect(() => {
    onEventRef.current = onEvent
    refreshRef.current = refresh
  })
  const key = events.join("\n")

  useEffect(() => {
    if (!enabled) return
    let disposed = false
    const unsubscribers: Array<() => void> = []
    const subscribeOne = async (event: string) => {
      const unsubscribe = await subscribe<unknown>(event, (payload) => {
        onEventRef.current(event, payload)
      })
      if (disposed) unsubscribe()
      else unsubscribers.push(unsubscribe)
    }
    // Read only once every subscription is in place (or has failed).
    void Promise.allSettled(key.split("\n").map(subscribeOne)).then(() => {
      if (!disposed) refreshRef.current()
    })
    const heal = () => refreshRef.current()
    window.addEventListener("focus", heal)
    const offReconnect = onTransportReconnect(heal)
    return () => {
      disposed = true
      for (const fn of unsubscribers) fn()
      window.removeEventListener("focus", heal)
      offReconnect?.()
    }
  }, [enabled, key])
}

/**
 * A value re-read on every broadcast of `events`. Every read issued and every
 * broadcast heard bumps a sequence number; an answer is applied only if
 * nothing newer happened since it was asked.
 */
function useFollowedRead<T>(
  events: readonly string[],
  read: () => Promise<T>
): {
  value: T | null | undefined
  refresh: () => Promise<void>
} {
  const [enabled] = useState(hasRemoteAccessUi)
  /** `undefined` until the first answer (or for good where there is no
   *  remote access UI); `null` when the first read failed. */
  const [value, setValue] = useState<T | null | undefined>(undefined)
  const seqRef = useRef(0)
  const aliveRef = useRef(true)
  const readRef = useRef(read)
  useEffect(() => {
    readRef.current = read
  })

  const refresh = useCallback(async () => {
    if (!enabled) return
    const seq = ++seqRef.current
    try {
      const next = await readRef.current()
      if (aliveRef.current && seq === seqRef.current) setValue(next)
    } catch {
      // Keep the last known answer; the next broadcast or refocus re-asks.
      // A first read that fails (a backend without relay access) says so.
      if (aliveRef.current && seq === seqRef.current) {
        setValue((prev) => (prev === undefined ? null : prev))
      }
    }
  }, [enabled])

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  useFollow(
    enabled,
    events,
    () => {
      seqRef.current++
      void refresh()
    },
    () => void refresh()
  )

  return { value, refresh }
}

const STATUS_EVENTS = [RELAY_STATUS_CHANGED_EVENT] as const
const DEVICE_EVENTS = [RELAY_DEVICES_CHANGED_EVENT] as const

/** Relay access as a whole. `status` is `undefined` until known (and where
 *  there is no remote access UI), `null` if it could not be read. */
export function useRelayStatus(): {
  status: RelayStatus | null | undefined
  refresh: () => Promise<void>
} {
  const { value, refresh } = useFollowedRead(STATUS_EVENTS, getRelayStatus)
  return { status: value, refresh }
}

/** Devices paired through a relay. `undefined` until known, `null` when
 *  the first read failed (a read failing later keeps the last list). */
export function useRelayDevices(): {
  devices: RelayDevice[] | null | undefined
  refresh: () => Promise<void>
} {
  const { value, refresh } = useFollowedRead(DEVICE_EVENTS, listRelayDevices)
  return { devices: value, refresh }
}

const CLIENT_EVENTS = [DIRECT_ACCESS_CLIENTS_CHANGED_EVENT] as const
/** A phone's direct-access device comes and goes with its relay device
 *  (their device group): a relay device list change may be one of them. */
const DIRECT_DEVICE_EVENTS = [
  DIRECT_ACCESS_CLIENTS_CHANGED_EVENT,
  RELAY_DEVICES_CHANGED_EVENT,
] as const

/** Browsers holding their own direct-access device token. A browser
 *  connecting or leaving (`online`) is announced as a client count change,
 *  and so is a removal (its sockets close); a read failure keeps the last
 *  list, `null` when the first read failed. `undefined` until known. */
export function useDirectDevices(): {
  devices: DirectDevice[] | null | undefined
  refresh: () => Promise<void>
} {
  const { value, refresh } = useFollowedRead(
    DIRECT_DEVICE_EVENTS,
    listDirectDevices
  )
  return { devices: value, refresh }
}

/** Browsers using direct access right now; `undefined` until known. The
 *  broadcast carries the count itself. */
export function useDirectAccessClients(): number | undefined {
  const [enabled] = useState(hasRemoteAccessUi)
  const [online, setOnline] = useState<number | undefined>(undefined)
  const seqRef = useRef(0)
  const aliveRef = useRef(true)

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  const refresh = useCallback(async () => {
    const seq = ++seqRef.current
    try {
      const next = await getDirectAccessClients()
      if (aliveRef.current && seq === seqRef.current) setOnline(next.online)
    } catch {
      // Keep the last known count.
    }
  }, [])

  useFollow(
    enabled,
    CLIENT_EVENTS,
    (_event, payload) => {
      // Newer than any read in flight.
      seqRef.current++
      const count = (payload as Partial<DirectAccessClients> | null)?.online
      if (typeof count === "number") setOnline(count)
      else void refresh()
    },
    () => void refresh()
  )

  return online
}

interface ApprovalSource<T> {
  list: () => Promise<T[]>
  requested: string
  resolved: string
  /** Events that say nothing about the requests themselves, only whether
   *  the pending ones can be allowed: re-read while any is pending. */
  recheck: readonly string[]
}

const RELAY_APPROVALS: ApprovalSource<RelayApprovalRequest> = {
  // Looked up when called, not when this module loads.
  list: () => listRelayApprovals(),
  requested: RELAY_APPROVAL_REQUESTED_EVENT,
  resolved: RELAY_APPROVAL_RESOLVED_EVENT,
  // Whether a request can be allowed (`noCapacity`) follows the devices and
  // the relays online; the backend works it out anew on every list read.
  recheck: [RELAY_DEVICES_CHANGED_EVENT, RELAY_STATUS_CHANGED_EVENT],
}

const DIRECT_APPROVALS: ApprovalSource<DirectApprovalRequest> = {
  list: () => listDirectApprovals(),
  requested: DIRECT_APPROVAL_REQUESTED_EVENT,
  resolved: DIRECT_APPROVAL_RESOLVED_EVENT,
  recheck: [],
}

function isApprovalRequest(
  value: unknown
): value is { id: string; expiresAt: number } {
  if (!value || typeof value !== "object") return false
  const v = value as { id?: unknown; expiresAt?: unknown }
  return typeof v.id === "string" && typeof v.expiresAt === "number"
}

/**
 * Approvals of one kind waiting for a decision, oldest first. `expiresAt` is
 * on this window's clock (see {@link toLocalDeadline}); requests drop out on
 * their own once it passes, as well as when the backend announces them
 * resolved.
 */
function usePendingApprovals<T extends { id: string; expiresAt: number }>(
  source: ApprovalSource<T>
): T[] {
  const [enabled] = useState(hasRemoteAccessUi)
  const [requests, setRequests] = useState<T[]>([])
  const seqRef = useRef(0)
  const aliveRef = useRef(true)
  /** Every request announced resolved: a list read that was in flight when
   *  it went must not bring it back. (A handful of ids a session.) */
  const resolvedRef = useRef(new Set<string>())
  /** Whether any request is pending, for the re-reads below. */
  const pendingRef = useRef(false)

  useEffect(() => {
    pendingRef.current = requests.length > 0
  }, [requests])

  useEffect(() => {
    aliveRef.current = true
    return () => {
      aliveRef.current = false
    }
  }, [])

  const refresh = useCallback(async () => {
    const seq = ++seqRef.current
    let list: T[]
    try {
      list = await source.list()
    } catch {
      return
    }
    if (!aliveRef.current) return
    const now = Date.now()
    const fresh: T[] = []
    for (const r of list) {
      if (resolvedRef.current.has(r.id)) continue
      fresh.push({ ...r, expiresAt: toLocalDeadline(r.expiresAt, now) })
    }
    // Nothing heard since the read was asked: the snapshot is the truth (it
    // also clears requests whose resolution this window missed). Otherwise
    // keep what the events brought and add what is missing.
    const current = seq === seqRef.current
    setRequests((prev) => {
      const base = current ? [] : prev
      const ids = new Set(base.map((r) => r.id))
      const merged = [...base]
      for (const r of fresh) {
        if (ids.has(r.id)) continue
        const known = prev.find((p) => p.id === r.id)
        // A request this window already counts down keeps its deadline;
        // the rest (`noCapacity`) is the backend's latest word.
        merged.push(known ? { ...r, expiresAt: known.expiresAt } : r)
      }
      return merged
    })
  }, [source])

  useFollow(
    enabled,
    [source.requested, source.resolved, ...source.recheck],
    (event, payload) => {
      if (source.recheck.includes(event)) {
        if (pendingRef.current) void refresh()
        return
      }
      seqRef.current++
      if (event === source.requested) {
        if (!isApprovalRequest(payload)) return
        const request = {
          ...(payload as T),
          expiresAt: toLocalDeadline(payload.expiresAt, Date.now()),
        }
        setRequests((prev) => {
          const at = prev.findIndex((r) => r.id === request.id)
          if (at === -1) return [...prev, request]
          const next = [...prev]
          next[at] = request
          return next
        })
        return
      }
      const id = (payload as { id?: unknown } | null)?.id
      if (typeof id !== "string") return
      resolvedRef.current.add(id)
      setRequests((prev) => prev.filter((r) => r.id !== id))
    },
    () => void refresh()
  )

  // Drop each request once its deadline passes, so a missed resolution never
  // leaves a dialog up.
  useEffect(() => {
    if (requests.length === 0) return
    const next = Math.min(...requests.map((r) => r.expiresAt))
    const expire = () => {
      const now = Date.now()
      setRequests((prev) => prev.filter((r) => r.expiresAt > now))
    }
    const timer = setTimeout(expire, Math.max(0, next - Date.now()) + 50)
    return () => clearTimeout(timer)
  }, [requests])

  return requests
}

/** Pairing approvals through a relay waiting for a decision, oldest first
 *  (see {@link usePendingApprovals}). */
export function useRelayApprovals(): RelayApprovalRequest[] {
  return usePendingApprovals(RELAY_APPROVALS)
}

/** Devices that scanned the direct-access code, waiting for a decision. */
export function useDirectApprovals(): DirectApprovalRequest[] {
  return usePendingApprovals(DIRECT_APPROVALS)
}
