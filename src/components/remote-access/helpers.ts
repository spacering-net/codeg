"use client"

import { useEffect, useState } from "react"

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

/** Settings → Remote access, in the settings window (desktop) or a new
 *  window (web). */
export function openRemoteAccessSettings(): void {
  openSettingsWindow("remote-access").catch((err) => {
    console.error("[RemoteAccess] failed to open settings:", err)
  })
}
