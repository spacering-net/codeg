"use client"

/**
 * Puts pairing approvals in front of the person, one at a time, oldest
 * first, wherever they are working: every workspace and settings window of
 * the desktop, and a browser on codeg-server's direct access. Each window
 * shows the same queue; an answer given in one resolves the request
 * everywhere (the backend announces it).
 *
 * Mounted once, in the root layout. Other routes (the pet, the computer-use
 * markers, the login page) stay out, as do remote-desktop windows and the app
 * inside the relay Shell — a paired device can never approve another.
 */

import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { usePathname } from "next/navigation"

import {
  hasRemoteAccessUi,
  useRelayApprovals,
} from "@/lib/remote-access/use-remote-access"

import { ApprovalDialog } from "./approval-dialog"

const ROUTES = ["/workspace", "/settings"]

/** Whether a window on `pathname` takes approvals. */
export function showsApprovals(pathname: string): boolean {
  const path = pathname.replace(/\/+$/, "") || "/"
  return ROUTES.some((p) => path === p || path.startsWith(`${p}/`))
}

/**
 * The requests set aside while the person makes room in the device list
 * (the dialog would block it), shared by every window of the app: "Manage
 * devices" opens the Settings window, whose own queue must not put the
 * request back in front of the list. A JSON array of request ids.
 */
const SET_ASIDE_KEY = "codeg:relay-approvals-set-aside"
/** Plenty for the requests pending at once; bounds what a crash leaves. */
const MAX_SET_ASIDE = 32

const setAsideListeners = new Set<() => void>()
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
  for (const listener of setAsideListeners) listener()
}

function subscribeSetAside(onChange: () => void): () => void {
  setAsideListeners.add(onChange)
  // Another window wrote it.
  const onStorage = (e: StorageEvent) => {
    if (e.key === SET_ASIDE_KEY || e.key === null) onChange()
  }
  window.addEventListener("storage", onStorage)
  return () => {
    setAsideListeners.delete(onChange)
    window.removeEventListener("storage", onStorage)
  }
}

function ApprovalQueue() {
  const requests = useRelayApprovals()
  /** Answered here: hidden at once, before the backend's resolution
   *  arrives. */
  const [answered, setAnswered] = useState<ReadonlySet<string>>(() => new Set())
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
  const head = queue[0]
  if (!head) return null
  return (
    <ApprovalDialog
      key={head.id}
      request={head}
      queued={queue.length - 1}
      onDecided={(id) => setAnswered((prev) => new Set(prev).add(id))}
      onManageDevices={(id) =>
        writeSetAside([
          ...parseSetAside(setAsideRaw()).filter((other) => other !== id),
          id,
        ])
      }
    />
  )
}

export function RemoteAccessApprovalHost() {
  const pathname = usePathname()
  const [enabled] = useState(hasRemoteAccessUi)
  if (!enabled || !showsApprovals(pathname ?? "")) return null
  return <ApprovalQueue />
}
