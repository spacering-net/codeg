"use client"

// JS-level `acp://event` fanout: subscriber context and `useAcpEvent`.

import { createContext, useContext, useEffect, useRef } from "react"
import type { EventEnvelope } from "@/lib/types"

// ── Event subscriber context ──
//
// JS-level fanout of `acp://event` envelopes. The provider owns the single
// physical Tauri/WebSocket subscription; consumers register callbacks here
// instead of opening a second listener. See `useAcpEvent` below.

/** How an envelope reached the subscribers, when that matters to them. */
export interface AcpEventDelivery {
  /**
   * Synthesized by `seedDelegationsFromSnapshot` from a snapshot's
   * `active_delegations` rather than received live: the `delegation_started`
   * of a delegation that was ALREADY running when this client attached — so its
   * child is mid-turn, and may already be parked on the user.
   */
  seededFromSnapshot: boolean
}

type EventSubscriberHandler = (
  envelope: EventEnvelope,
  delivery?: AcpEventDelivery
) => void
export type EventSubscriberRef = { current: EventSubscriberHandler }

export interface AcpEventSubscriberApi {
  subscribers: Set<EventSubscriberRef>
}

const AcpEventSubscriberContext = createContext<AcpEventSubscriberApi | null>(
  null
)

/**
 * Subscribe to `acp://event` envelopes via the provider's primary listener.
 *
 * The handler is invoked AFTER the context's reducer has dispatched its own
 * actions for that envelope (state is consistent at fire time). It also
 * inherits the provider's `seq` dedup — duplicates the primary listener
 * would skip are skipped here too. Unmapped events (no `contextKey`) do
 * NOT fan out.
 *
 * Stability: the latest `handler` is stored in a ref each render, so callers
 * may pass an inline function. There is no need for caller-side refs to keep
 * the subscription stable across renders.
 *
 * Errors thrown by `handler` are caught and logged so a single buggy
 * subscriber cannot break the central listener.
 */
export function useAcpEvent(handler: EventSubscriberHandler): void {
  const ctx = useContext(AcpEventSubscriberContext)
  if (!ctx) {
    throw new Error("useAcpEvent must be used within AcpConnectionsProvider")
  }
  const handlerRef = useRef(handler)
  // Re-sync each render so the latest closure is used at fire time.
  useEffect(() => {
    handlerRef.current = handler
  })
  // Register / unregister exactly once. Set-of-refs (not Set-of-functions)
  // so unmount cleanup matches the original entry even though `handler`
  // identity may change between renders.
  useEffect(() => {
    const ref = handlerRef
    ctx.subscribers.add(ref)
    return () => {
      ctx.subscribers.delete(ref)
    }
  }, [ctx])
}

export { AcpEventSubscriberContext }
