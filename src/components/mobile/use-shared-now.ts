"use client"

import { useSyncExternalStore } from "react"

/** How often the phone's lists renew their "5 minutes ago" and "running
 *  12 min" times. */
const TICK_MS = 30_000

/**
 * One clock for every row of every phone list: a single interval, running
 * only while something reads it and the page is visible, instead of one
 * timer per mounted row (a long list kept behind another tab would hold a
 * hundred of them). Back on screen it ticks at once, so no time is shown a
 * whole hidden stretch out of date.
 */
let now = Date.now()
let timer: number | null = null
const listeners = new Set<() => void>()

function tick() {
  now = Date.now()
  for (const listener of listeners) listener()
}

function start() {
  if (timer === null && !document.hidden) {
    timer = window.setInterval(tick, TICK_MS)
  }
}

function stop() {
  if (timer !== null) {
    window.clearInterval(timer)
    timer = null
  }
}

function onVisibilityChange() {
  if (document.hidden) {
    stop()
  } else {
    tick()
    start()
  }
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  if (listeners.size === 1) {
    document.addEventListener("visibilitychange", onVisibilityChange)
    start()
  }
  return () => {
    listeners.delete(listener)
    if (listeners.size === 0) {
      stop()
      document.removeEventListener("visibilitychange", onVisibilityChange)
    }
  }
}

function getSnapshot(): number {
  // Stopped (nothing read it, or the page was hidden): a reader arriving
  // later gets the time now, not the one the clock stopped on — nor one
  // ahead of it, after the system clock was set back. Renewed once per
  // tick's length, so reads within one render agree.
  const since = Date.now() - now
  if (timer === null && (since >= TICK_MS || since < 0)) now = Date.now()
  return now
}

/** The current time, renewed every 30 s by the one shared clock. */
export function useSharedNow(): number {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}
