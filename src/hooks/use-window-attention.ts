"use client"

import { useSyncExternalStore } from "react"

/**
 * Is the user looking at this window: the document is visible and the window
 * has focus. What "seen" means for read state — a conversation on screen in a
 * window behind another one, or in a hidden browser tab, is not seen.
 */
function attending(): boolean {
  return document.visibilityState === "visible" && document.hasFocus()
}

function subscribe(onChange: () => void): () => void {
  window.addEventListener("focus", onChange)
  window.addEventListener("blur", onChange)
  document.addEventListener("visibilitychange", onChange)
  return () => {
    window.removeEventListener("focus", onChange)
    window.removeEventListener("blur", onChange)
    document.removeEventListener("visibilitychange", onChange)
  }
}

export function useWindowAttention(): boolean {
  return useSyncExternalStore(subscribe, attending, () => false)
}
