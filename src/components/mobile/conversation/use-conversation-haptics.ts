"use client"

import { useEffect } from "react"

import {
  useConnectionStore,
  type ConnectionState,
} from "@/contexts/acp-connections-context"
import { nativeHaptic, type NativeHaptic } from "@/lib/native-shell"

/** What of a conversation's connection a tap follows. */
export interface HapticSnapshot {
  prompting: boolean
  /** A permission, a question or a plan waits for the person. */
  waiting: boolean
}

export function hapticSnapshot(
  conn: ConnectionState | undefined
): HapticSnapshot {
  return {
    prompting: conn?.status === "prompting",
    waiting: Boolean(
      conn?.pendingPermission ||
      conn?.pendingQuestion ||
      conn?.pendingAskQuestion ||
      conn?.pendingPlanApproval
    ),
  }
}

/**
 * The tap for going from `prev` to `next`: something starts waiting for the
 * person (`warning`, over anything else), a turn starts (`light`: the message
 * went) or ends (`success`).
 */
export function hapticFor(
  prev: HapticSnapshot,
  next: HapticSnapshot
): NativeHaptic | null {
  if (next.waiting && !prev.waiting) return "warning"
  if (next.prompting && !prev.prompting) return "light"
  if (!next.prompting && prev.prompting) return "success"
  return null
}

/**
 * Inside the Codeg mobile app, taps for what happens in the conversation on
 * screen (`key`: its tab; `null` when none is): its message sent, its turn
 * finished, a permission or a question shown. Only changes from here on:
 * opening a conversation mid-turn taps nothing.
 */
export function useConversationHaptics(key: string | null): void {
  const connections = useConnectionStore()
  useEffect(() => {
    if (key === null) return
    let last = hapticSnapshot(connections.getConnection(key))
    return connections.subscribeKey(key, () => {
      const next = hapticSnapshot(connections.getConnection(key))
      const kind = hapticFor(last, next)
      last = next
      if (kind) nativeHaptic(kind)
    })
  }, [key, connections])
}
