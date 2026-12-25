"use client"

import { createContext, useContext } from "react"

import type { ItemId } from "@/lib/agent-contract"
import { selectTranscriptItem } from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"
import {
  runningTurnOf,
  turnOfItem,
} from "@/stores/conversation-runtime/transcript"

/** The connection a transcript follows, for the parts that act on it. */
export interface OwnConnection {
  /** The key it is held under (`useAcpActions().reconnect`). */
  contextKey: string
  /** The conversation it drives, as the runtime store keys it. */
  conversationId: number
}

/** Null where there is none this surface may act on: a viewer's, a read-only
 *  transcript, a conversation with no live connection. */
const OwnConnectionContext = createContext<OwnConnection | null>(null)

export const OwnConnectionProvider = OwnConnectionContext.Provider

/** The surface's own connection: null for a viewer, and wherever there is
 *  none to act on. */
export function useOwnConnection(): OwnConnection | null {
  return useContext(OwnConnectionContext)
}

/** The surface's own connection while the turn `itemId` belongs to is still
 *  open; null once it ended, and wherever there is no such connection. */
export function useConnectionOfOpenTurn(
  itemId: ItemId | undefined
): OwnConnection | null {
  const own = useContext(OwnConnectionContext)
  const open = useConversationRuntimeStore((state) => {
    if (own === null || itemId === undefined) return false
    const transcript = state.byConversationId.get(
      own.conversationId
    )?.transcript
    const item = selectTranscriptItem(state, own.conversationId, itemId)
    if (!transcript || !item) return false
    const running = runningTurnOf(transcript)
    return running !== null && turnOfItem(transcript, item) === running.turn_id
  })
  return open ? own : null
}
