"use client"

import { useEffect } from "react"

import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { InboxSummary } from "@/lib/types"
import {
  getWebConnectionSnapshot,
  subscribeWebConnection,
} from "@/lib/transport/web-connection-store"
import {
  applyInboxSummary,
  markInboxStale,
  refreshInbox,
} from "@/stores/inbox-store"

const INBOX_CHANGED_EVENT = "inbox://changed"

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

    // At once: subscribing waits for the socket, and the list is not kept
    // waiting for that.
    void refreshInbox()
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
      // Again once subscribed (or not): what was published between the first
      // fetch and here was missed.
      .finally(() => {
        if (!disposed) void refreshInbox()
      })

    const offReconnect = onTransportReconnect(() => void refreshInbox())
    const onVisible = () => {
      if (document.visibilityState === "visible") void refreshInbox()
    }
    document.addEventListener("visibilitychange", onVisible)
    const offLink = subscribeWebConnection(() => {
      if (getWebConnectionSnapshot() !== "connected") markInboxStale()
    })

    return () => {
      disposed = true
      unlisten?.()
      offReconnect?.()
      offLink()
      document.removeEventListener("visibilitychange", onVisible)
    }
  }, [])
  return null
}
