"use client"

import { useEffect } from "react"

import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { InboxSummary } from "@/lib/types"
import { applyInboxSummary, refreshInbox } from "@/stores/inbox-store"

export const INBOX_CHANGED_EVENT = "inbox://changed"

/**
 * Keeps the inbox store current for as long as the phone UI is up: every
 * publication of `inbox://changed`, and the whole inbox fetched again on
 * start, after the connection comes back (what was published meanwhile was
 * lost) and on coming back to the foreground (a phone's browser may have
 * frozen the page).
 */
export function InboxSync() {
  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | null = null

    void subscribe<InboxSummary>(INBOX_CHANGED_EVENT, (summary) => {
      if (!disposed) applyInboxSummary(summary)
    })
      .then((off) => {
        if (disposed) off()
        else unlisten = off
      })
      .catch((err) => {
        console.warn("[Inbox] subscribe failed:", err)
      })
      // Subscribed (or not) before the first fetch: nothing published in
      // between is missed.
      .finally(() => {
        if (!disposed) void refreshInbox()
      })

    const offReconnect = onTransportReconnect(() => void refreshInbox())
    const onVisible = () => {
      if (document.visibilityState === "visible") void refreshInbox()
    }
    document.addEventListener("visibilitychange", onVisible)

    return () => {
      disposed = true
      unlisten?.()
      offReconnect?.()
      document.removeEventListener("visibilitychange", onVisible)
    }
  }, [])
  return null
}
