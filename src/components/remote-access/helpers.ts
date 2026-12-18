"use client"

import { useEffect, useRef, useState } from "react"

import { openSettingsWindow } from "@/lib/api"
import { REMOTE_ACCESS_REQUEST_TTL_MS } from "@/lib/remote-access/use-remote-access"

const MAX_SECONDS = REMOTE_ACCESS_REQUEST_TTL_MS / 1000

/**
 * Whole seconds until `deadline` (on this window's clock), ticking once a
 * second; 0 once it has passed or with no deadline. Never more than the
 * backend's five-minute term, so a clock last read long before the deadline
 * arrived cannot show more for the one second until the next tick.
 */
export function useSecondsLeft(deadline: number | null): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (deadline === null) return
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [deadline])
  if (deadline === null) return 0
  const left = Math.ceil((deadline - now) / 1000)
  return Math.min(MAX_SECONDS, Math.max(0, left))
}

/** `4:05` for 245 seconds. */
export function formatCountdown(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds))
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`
}

/**
 * Asks Settings → Remote access to open SpaceRing's region dialog as it
 * comes up: the status bar's "turn on with SpaceRing" when no region was
 * chosen yet. Settings opens in another window (whose address the backend
 * makes), so the ask goes through storage shared by every window of the app:
 * the moment it was made, in Unix ms. A page already open hears it as a
 * storage event; one opening reads it as it mounts.
 */
export const CHOOSE_SRN_REGION_KEY = "codeg:relay-choose-srn-region"
/** An ask older than this was never picked up (the window did not open). */
const CHOOSE_SRN_REGION_TTL_MS = 60_000

/** Settings → Remote access, in the settings window (desktop) or a new
 *  window (web); `chooseRegion` opens SpaceRing's region dialog there. */
export function openRemoteAccessSettings(
  options: { chooseRegion?: boolean } = {}
): void {
  if (options.chooseRegion) {
    try {
      window.localStorage.setItem(CHOOSE_SRN_REGION_KEY, String(Date.now()))
    } catch {
      // Storage unavailable: Settings opens without the dialog.
    }
  }
  openSettingsWindow("remote-access").catch((err) => {
    console.error("[RemoteAccess] failed to open settings:", err)
  })
}

/** Takes a pending ask for SpaceRing's region dialog: true once per ask,
 *  and only while it is fresh. */
export function takeChooseSrnRegionRequest(now = Date.now()): boolean {
  let raw: string | null
  try {
    raw = window.localStorage.getItem(CHOOSE_SRN_REGION_KEY)
    if (raw === null) return false
    window.localStorage.removeItem(CHOOSE_SRN_REGION_KEY)
  } catch {
    return false
  }
  const at = Number(raw)
  return (
    Number.isFinite(at) && now - at >= 0 && now - at <= CHOOSE_SRN_REGION_TTL_MS
  )
}

/** Calls `onAsk` for every ask for SpaceRing's region dialog: one waiting
 *  when this mounts, and each made later in another window. */
export function useChooseSrnRegionRequests(onAsk: () => void): void {
  const onAskRef = useRef(onAsk)
  useEffect(() => {
    onAskRef.current = onAsk
  })
  useEffect(() => {
    if (takeChooseSrnRegionRequest()) onAskRef.current()
    const onStorage = (e: StorageEvent) => {
      if (e.key !== CHOOSE_SRN_REGION_KEY || e.newValue === null) return
      if (takeChooseSrnRegionRequest()) onAskRef.current()
    }
    window.addEventListener("storage", onStorage)
    return () => window.removeEventListener("storage", onStorage)
  }, [])
}
