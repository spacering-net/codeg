"use client"

import { useEffect } from "react"

import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { useWindowAttention } from "@/hooks/use-window-attention"
import { markConversationRead } from "@/lib/api"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

// The latest `seen` reported per conversation from this window, so the same
// turn is reported once however often the marker re-renders or remounts.
const reported = new Map<number, number>()

function reportSeen(conversationId: number, seen: number) {
  const last = reported.get(conversationId)
  if (last != null && last >= seen) return
  reported.set(conversationId, seen)
  markConversationRead(conversationId, seen).catch((e) => {
    // Let the next look try again.
    if (reported.get(conversationId) === seen) reported.delete(conversationId)
    console.error("[read] mark conversation read failed", e)
  })
}

/** Test seam: forget what was reported. */
export function __resetReportedReadsForTests() {
  reported.clear()
}

/**
 * Marks a conversation read while it is seen. Rendered by a host next to a
 * conversation view it shows — the desktop detail panel for each tab on
 * screen, the phone's conversation screen — and only while shown; renders
 * nothing.
 *
 * Seen = mounted (the host shows it), nothing covers it (`useOverlayHostHidden`
 * — the workspace hidden, the files pane maximized, the phone's other pane)
 * and the window has the user's attention (`useWindowAttention`). What it reports is the `turn_ended_at` of the turn
 * on screen, never "now": a turn that ends after the window lost focus stays
 * unread, and the backend clamps and only moves the watermark forward.
 */
export function ConversationReadMarker({
  conversationId,
}: {
  conversationId: number
}) {
  const covered = useOverlayHostHidden()
  const attending = useWindowAttention() && !covered
  const turnEndedAt = useAppWorkspaceStore(
    (s) =>
      s.conversations.find((c) => c.id === conversationId)?.turn_ended_at ??
      null
  )
  const readThroughAt = useAppWorkspaceStore(
    (s) =>
      s.conversations.find((c) => c.id === conversationId)?.read_through_at ??
      null
  )

  useEffect(() => {
    if (!attending || turnEndedAt == null) return
    if (readThroughAt != null && readThroughAt >= turnEndedAt) return
    reportSeen(conversationId, turnEndedAt)
  }, [attending, conversationId, turnEndedAt, readThroughAt])

  return null
}
