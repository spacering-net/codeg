"use client"

import { useSyncExternalStore } from "react"

const listeners = new Set<() => void>()
let listening = false

function handleVisibilityChange(): void {
  for (const listener of listeners) listener()
}

function attachIfNeeded(): void {
  if (listening || typeof document === "undefined") return
  listening = true
  document.addEventListener("visibilitychange", handleVisibilityChange)
}

function detachIfUnused(): void {
  if (!listening || listeners.size > 0 || typeof document === "undefined")
    return
  listening = false
  document.removeEventListener("visibilitychange", handleVisibilityChange)
}

/** Whether the browser window/webview is currently visible (`visibilityState !== "hidden"`). */
export function isDocumentVisible(): boolean {
  return (
    typeof document === "undefined" || document.visibilityState !== "hidden"
  )
}

/** Subscribe to `document` `visibilitychange` through a single shared listener. */
export function subscribeDocumentVisibility(listener: () => void): () => void {
  listeners.add(listener)
  attachIfNeeded()
  return () => {
    listeners.delete(listener)
    detachIfUnused()
  }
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
