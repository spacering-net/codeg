import { create } from "zustand"

import { usageLimitsRefresh, usageLimitsSnapshot } from "@/lib/api"
import { subscribe } from "@/lib/platform"
import type { UnsubscribeFn } from "@/lib/transport/types"
import type { UsageLimitsSnapshot } from "@/lib/types"
import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"

export const USAGE_LIMITS_UPDATED_EVENT = "usage-limits://updated"

/** How often a watched page asks; each location decides whether it is due. */
const WATCH_TICK_MS = 60_000

/** Whether `next` is at least as new as `held`. A command's answer can land
 *  after an event the backend produced later; the revision tells. */
export function isNewerSnapshot(
  held: UsageLimitsSnapshot | null,
  next: UsageLimitsSnapshot
): boolean {
  return (
    !held ||
    held.generation !== next.generation ||
    next.revision >= held.revision
  )
}

/**
 * The latest usage-limits snapshot, shared by the limits page and the turn
 * failure line. The backend pushes a whole snapshot on every change
 * (`usage-limits://updated`), so the store only ever replaces it — with a
 * newer one.
 *
 * Listening starts with the first reader and lasts for the window's life: the
 * event only fires while something reads or a Claude session reports.
 *
 * Reads happen only while someone looks (plan §7): the limits tab and the
 * status bar summary each `watch()` while on screen, and while any does, the
 * backend is asked once a minute — once, however many watch — and reads
 * whatever is due.
 */
interface UsageLimitsState {
  snapshot: UsageLimitsSnapshot | null
  offer: (snapshot: UsageLimitsSnapshot) => void
  /** Fetch the snapshot once and start listening, if not already. */
  ensure: () => void
  /** Ask for due reads now and every minute until the returned stop. */
  watch: () => () => void
}

let listening: Promise<UnsubscribeFn> | null = null
let loading = false
let watchers = 0
let ticker: number | null = null

function askForDueReads() {
  if (typeof document !== "undefined" && document.visibilityState === "hidden")
    return
  usageLimitsRefresh()
    .then((next) => useUsageLimitsStore.getState().offer(next))
    .catch(() => {})
}

export const useUsageLimitsStore = create<UsageLimitsState>((set, get) => ({
  snapshot: null,
  offer: (snapshot) => {
    if (isNewerSnapshot(get().snapshot, snapshot)) set({ snapshot })
  },
  ensure: () => {
    if (!listening) {
      listening = subscribe<UsageLimitsSnapshot>(
        USAGE_LIMITS_UPDATED_EVENT,
        (snapshot) => get().offer(snapshot)
      )
    }
    if (get().snapshot || loading) return
    loading = true
    usageLimitsSnapshot()
      .then((snapshot) => get().offer(snapshot))
      .catch(() => {})
      .finally(() => {
        loading = false
      })
  },
  watch: () => {
    get().ensure()
    watchers += 1
    // A new look asks at once; the backend skips what is not due.
    askForDueReads()
    if (ticker === null)
      ticker = window.setInterval(askForDueReads, WATCH_TICK_MS)
    let stopped = false
    return () => {
      if (stopped) return
      stopped = true
      watchers -= 1
      if (watchers === 0 && ticker !== null) {
        window.clearInterval(ticker)
        ticker = null
      }
    }
  },
}))

registerBackendScopedStoreReset(() => {
  void listening?.then((unsubscribe) => unsubscribe())
  listening = null
  loading = false
  useUsageLimitsStore.setState({ snapshot: null })
})
