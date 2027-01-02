"use client"

import { useEffect } from "react"

import {
  useConnectionStore,
  type ConnectionState,
} from "@/contexts/acp-connections-context"
import type { AgentRequest } from "@/lib/agent-contract"
import { nativeHaptic, type NativeHaptic } from "@/lib/native-shell"
import { selectOpenRequests } from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"
import { useTabStore } from "@/stores/tab-store"

/** What of a conversation a tap follows. */
export interface HapticSnapshot {
  prompting: boolean
  /** A turn runs, agents it started have work left, or a question it went on
   *  without still waits: it goes on when they report, or the person answers. */
  working: boolean
  /** A request — an approval, a question, a plan, a form — waits for the
   *  person. */
  waiting: boolean
}

export function hapticSnapshot(
  conn:
    | Pick<
        ConnectionState,
        "status" | "agentsAtWork" | "agentsMail" | "agentsAsks"
      >
    | undefined,
  requests: readonly AgentRequest[]
): HapticSnapshot {
  const prompting = conn?.status === "prompting"
  return {
    prompting,
    working:
      prompting ||
      (conn !== undefined &&
        (conn.agentsAtWork.length > 0 || conn.agentsMail || conn.agentsAsks)),
    waiting: requests.length > 0,
  }
}

/**
 * The tap for going from `prev` to `next`: something starts waiting for the
 * person (`warning`, over anything else), a turn starts (`light`: the message
 * went), or the work is over (`success`).
 */
export function hapticFor(
  prev: HapticSnapshot,
  next: HapticSnapshot
): NativeHaptic | null {
  if (next.waiting && !prev.waiting) return "warning"
  if (next.prompting && !prev.prompting) return "light"
  if (!next.working && prev.working) return "success"
  return null
}

const NO_REQUESTS: AgentRequest[] = []

/** The open requests of the conversation tab `key` shows, by its runtime
 *  conversation. */
function openRequestsOfTab(key: string): readonly AgentRequest[] {
  const tab = useTabStore.getState().tabs.find((t) => t.id === key)
  const conversationId = tab
    ? (tab.runtimeConversationId ?? tab.conversationId)
    : null
  if (conversationId == null) return NO_REQUESTS
  return selectOpenRequests(
    useConversationRuntimeStore.getState(),
    conversationId
  )
}

/**
 * Inside the Codeg mobile app, taps for what happens in the conversation on
 * screen (`key`: its tab; `null` when none is): its message sent, its work
 * finished, a request opened for the person. Only changes from here on:
 * opening a conversation mid-turn — or onto a request already open — taps
 * nothing.
 */
export function useConversationHaptics(key: string | null): void {
  const connections = useConnectionStore()
  useEffect(() => {
    if (key === null) return
    const read = () =>
      hapticSnapshot(connections.getConnection(key), openRequestsOfTab(key))
    let last = read()
    const update = () => {
      const next = read()
      const kind = hapticFor(last, next)
      last = next
      if (kind) nativeHaptic(kind)
    }
    // The turn's status is the connection's; the requests are the
    // conversation's, in the runtime store.
    const offConnection = connections.subscribeKey(key, update)
    const offRequests = useConversationRuntimeStore.subscribe(update)
    return () => {
      offConnection()
      offRequests()
    }
  }, [key, connections])
}
