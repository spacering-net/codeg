"use client"

import { useSyncExternalStore } from "react"

const WINDOW_HIDDEN_ATTR = "data-window-hidden"

const listeners = new Set<() => void>()
let listening = false

function syncWindowHiddenAttr(): void {
  if (typeof document === "undefined") return
  const hidden = document.visibilityState === "hidden"
  document.documentElement.toggleAttribute(WINDOW_HIDDEN_ATTR, hidden)
}

function handleVisibilityChange(): void {
  syncWindowHiddenAttr()
  for (const listener of listeners) listener()
}

function attachIfNeeded(): void {
  if (listening || typeof document === "undefined") return
  listening = true
  syncWindowHiddenAttr()
  document.addEventListener("visibilitychange", handleVisibilityChange)
}

function detachIfUnused(): void {
  if (!listening || listeners.size > 0 || typeof document === "undefined")
    return
  listening = false
  document.removeEventListener("visibilitychange", handleVisibilityChange)
  document.documentElement.removeAttribute(WINDOW_HIDDEN_ATTR)
}

/** Whether the browser window/webview is currently visible (`visibilityState !== "hidden"`). */
export function isDocumentVisible(): boolean {
  return (
    typeof document === "undefined" || document.visibilityState !== "hidden"
  )
}

/**
 * Subscribe to `document` `visibilitychange` through a single shared listener.
 * Also keeps `<html data-window-hidden>` synchronized while any subscriber is
 * attached so global CSS rules can pause infinite animations when minimized.
 */
export function subscribeDocumentVisibility(listener: () => void): () => void {
  listeners.add(listener)
  attachIfNeeded()
  return () => {
    listeners.delete(listener)
    detachIfUnused()
  }
}

/**
 * Keep `<html data-window-hidden>` updated for the lifetime of the root shell,
 * even on views with no `useDocumentVisible` consumers mounted.
 */
export function observeWindowHiddenAttribute(): () => void {
  return subscribeDocumentVisibility(() => {})
}

const SERVER_VISIBLE = () => true

/** Reactive mirror of `document.visibilityState !== "hidden"`. */
export function useDocumentVisible(): boolean {
  return useSyncExternalStore(
    subscribeDocumentVisibility,
    isDocumentVisible,
    SERVER_VISIBLE
  )
}
