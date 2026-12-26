"use client"

/**
 * DelegationContext — tracks live parent ↔ child delegation bindings
 * indexed by `parent_tool_use_id`.
 *
 * The parent's `delegate_to_agent` row needs to show the child
 * sub-session inline. Both wire events (`delegation_started` /
 * `delegation_completed`) are emitted on the *parent*'s connection stream by
 * the broker, so this context subscribes via the provider's `useAcpEvent`
 * fanout — which is fed by the Tauri firehose AND the per-connection attach
 * streams, so it behaves identically in desktop and web/server runtimes. It
 * filters the two delegation variants and exposes a tool-use-id-keyed lookup
 * so the row can resolve the binding by the field it already has in hand.
 *
 * State stays in-memory; persistence across reloads relies on the
 * parent_tool_use_id stored on the child's DB row (Phase 7).
 *
 * On the child's blocking prompts: attaching the child (below) is what makes
 * them visible at all. Open requests stay per connection — a child's is never
 * re-keyed onto the parent's row — but because the child IS a connection in the
 * store, `useDelegationCardModel` reads its pending prompts directly and badges
 * the delegation row "waiting", and both `SubAgentSessionDialog` and the
 * `get_delegation_status` row (`useDelegationTaskLive`, found by task id)
 * answer through the child's own connection id. Surfaces OUTSIDE this
 * transcript (the pet badge/panel, the work-task row, the parent LLM's view of
 * `get_delegation_status`) are handled in the backend, not here — see
 * `pet_list_active_sessions_core` and the broker's `blocked_on` (#447).
 */

import {
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react"

import type { AgentType, EventEnvelope } from "@/lib/types"
import {
  type AcpEventDelivery,
  useAcpActions,
  useAcpEvent,
} from "@/contexts/acp-connections-context"

export type DelegationStatus = "running" | "ok" | "err"

export interface DelegationBinding {
  parentConnectionId: string
  parentToolUseId: string
  childConnectionId: string
  childConversationId: number
  agentType: AgentType
  status: DelegationStatus
  errorCode?: string
  /** Bounded task text from `delegation_started`. The card's fallback when
   *  the tool call's `raw_input` never carried the arguments (Cursor's
   *  identity-less announcements). */
  task: string | null
  /** Broker-minted task id from `delegation_started`. */
  taskId: string | null
  /** The assistant the child runs as (then `agentType` is ITS agent), and its
   *  name when the delegation started; null for a plain agent delegation. */
  assistantId: number | null
  assistantName: string | null
  /** The owner's assistant it runs as (its uid); with it, `assistantId` is
   *  that assistant's row. */
  botUid: string | null
}

export interface DelegationContextValue {
  findByParentToolUseId(id: string): DelegationBinding | undefined
  findByChildConversationId(id: number): DelegationBinding | undefined
  /**
   * Resolve a binding by the broker-minted task id rather than the parent's
   * tool_use_id. `resume_delegation` needs this: it re-binds the child to the
   * ORIGINAL `delegate_to_agent` call's id, so the resume card's own
   * tool_call_id matches no binding — the task id is the only handle it holds.
   */
  findByTaskId(taskId: string): DelegationBinding | undefined
  /**
   * Every binding a parent connection's delegations left here, finished ones
   * included, in the order they started. The composer's running list takes
   * WHICH delegations still run from the parent's own `delegatedChildren`
   * (the backend's word, recovered by a snapshot) and only their identity from
   * here: a binding stays `running` forever if its completion event was
   * missed, and an async delegation is not tied to any one reply.
   */
  bindingsForParent(parentConnectionId: string): DelegationBinding[]
}

const DelegationContext = createContext<DelegationContextValue | null>(null)

export function useDelegation(): DelegationContextValue {
  const ctx = useContext(DelegationContext)
  if (!ctx) {
    throw new Error("useDelegation must be used within DelegationProvider")
  }
  return ctx
}

/**
 * Fixed lookups in place of the live provider — for surfaces that render chat
 * cards outside a workspace (the activity gallery page, component tests).
 */
export function StaticDelegationProvider({
  value,
  children,
}: {
  value: DelegationContextValue
  children: ReactNode
}) {
  return (
    <DelegationContext.Provider value={value}>
      {children}
    </DelegationContext.Provider>
  )
}

/** The lookups, or `null` outside `DelegationProvider` — for a card that only
 *  enriches itself from a live binding when there is one. */
export function useOptionalDelegation(): DelegationContextValue | null {
  return useContext(DelegationContext)
}

/** Grace period after `delegation_completed` before tearing down the
 *  synthetic child ConnectionState. Long enough for the parent UI to
 *  finish rendering the child's final assistant text from live state
 *  before falling through to the DB-persisted view. */
const CHILD_DETACH_GRACE_MS = 2_000

export function DelegationProvider({ children }: { children: ReactNode }) {
  const { attachDelegationChild, detachDelegationChild, bindTranscriptView } =
    useAcpActions()
  const [byToolUseId, setByToolUseId] = useState<
    Map<string, DelegationBinding>
  >(() => new Map())

  // Stable refs so the event-subscription effect doesn't tear down on
  // every action identity change (the actions object is memoized but
  // its members are stable callbacks; still, defensive ref-pinning
  // keeps the subscription stable across React's StrictMode double-effect).
  const attachRef = useRef(attachDelegationChild)
  const detachRef = useRef(detachDelegationChild)
  useEffect(() => {
    attachRef.current = attachDelegationChild
  }, [attachDelegationChild])
  useEffect(() => {
    detachRef.current = detachDelegationChild
  }, [detachDelegationChild])
  const bindRef = useRef(bindTranscriptView)
  useEffect(() => {
    bindRef.current = bindTranscriptView
  }, [bindTranscriptView])

  // Each running child's transcript binding, by parent_tool_use_id: its
  // conversation shows the child's transcript — snapshot and open requests —
  // whether or not any view of it is mounted, so the delegation rows can
  // offer what it is parked on. Released when the child is detached.
  const transcriptBindingsRef = useRef(new Map<string, () => void>())
  const bindChildTranscript = useCallback(
    (
      parentToolUseId: string,
      childConnectionId: string,
      childConversationId: number
    ) => {
      const bindings = transcriptBindingsRef.current
      bindings.get(parentToolUseId)?.()
      // A child lives under its own connection id as its context key.
      bindings.set(
        parentToolUseId,
        bindRef.current(childConnectionId, childConversationId)
      )
    },
    []
  )
  const releaseChildTranscript = useCallback((parentToolUseId: string) => {
    const bindings = transcriptBindingsRef.current
    bindings.get(parentToolUseId)?.()
    bindings.delete(parentToolUseId)
  }, [])

  // Pending detach timers — one per parent_tool_use_id. Started on
  // `delegation_completed`, cleared if a fresh `delegation_started`
  // arrives for the same parent_tool_use_id before the timer fires.
  const detachTimersRef = useRef(
    new Map<string, ReturnType<typeof setTimeout>>()
  )

  const cancelDetachTimer = useCallback((parentToolUseId: string) => {
    const timers = detachTimersRef.current
    const t = timers.get(parentToolUseId)
    if (t) {
      clearTimeout(t)
      timers.delete(parentToolUseId)
    }
  }, [])

  const handleEnvelope = useCallback(
    (envelope: EventEnvelope, delivery?: AcpEventDelivery) => {
      if (envelope.type === "delegation_started") {
        const next: DelegationBinding = {
          parentConnectionId: envelope.parent_connection_id,
          parentToolUseId: envelope.parent_tool_use_id,
          childConnectionId: envelope.child_connection_id,
          childConversationId: envelope.child_conversation_id,
          agentType: envelope.agent_type,
          status: "running",
          task: envelope.task_preview ?? null,
          taskId: envelope.task_id ?? null,
          assistantId: envelope.assistant_id ?? null,
          assistantName: envelope.assistant_name ?? null,
          botUid: envelope.bot_uid ?? null,
        }
        setByToolUseId((prev) => {
          const m = new Map(prev)
          m.set(envelope.parent_tool_use_id, next)
          return m
        })
        // Cancel any pending detach for this parent_tool_use_id —
        // delegation_started can be replayed after a partial flow
        // (e.g. reconnect), and an in-flight detach would tear the
        // child state down right as it returns.
        cancelDetachTimer(envelope.parent_tool_use_id)
        // Bound before it attaches, so the snapshot its attach loads lands
        // in its conversation.
        bindChildTranscript(
          envelope.parent_tool_use_id,
          envelope.child_connection_id,
          envelope.child_conversation_id
        )
        // Pull the child connection into the reducer so its
        // streaming text / tool calls / open requests reach
        // the parent's delegation row. A binding re-seeded from
        // the parent's snapshot names a child that is already mid-turn —
        // possibly parked on a permission it raised before this client
        // attached — so that one is hydrated from the child's own snapshot.
        attachRef.current({
          connectionId: envelope.child_connection_id,
          parentConnectionId: envelope.parent_connection_id,
          parentToolUseId: envelope.parent_tool_use_id,
          agentType: envelope.agent_type,
          hydrate: delivery?.seededFromSnapshot === true,
        })
        return
      }
      if (envelope.type === "delegation_completed") {
        setByToolUseId((prev) => {
          const existing = prev.get(envelope.parent_tool_use_id)
          // If we missed the start event (e.g. context mounted mid-flight,
          // reconnect, or snapshot replay that only re-delivered the
          // completion), synthesize a minimal binding so the parent UI still
          // shows the result — with the real agent_type the event now carries,
          // so the card renders the correct agent icon/label.
          const base: DelegationBinding = existing ?? {
            parentConnectionId: envelope.parent_connection_id,
            parentToolUseId: envelope.parent_tool_use_id,
            childConnectionId: envelope.child_connection_id,
            childConversationId: envelope.child_conversation_id,
            agentType: envelope.agent_type,
            status: "running",
            // Missed-start synthesis: the completion event carries no task
            // label; the card recovers it from the terminal meta instead.
            task: null,
            taskId: null,
            assistantId: envelope.assistant_id ?? null,
            assistantName: envelope.assistant_name ?? null,
            botUid: envelope.bot_uid ?? null,
          }
          const updated: DelegationBinding =
            envelope.result.kind === "ok"
              ? {
                  ...base,
                  status: "ok",
                }
              : {
                  ...base,
                  status: "err",
                  errorCode: envelope.result.error_code,
                }
          const m = new Map(prev)
          m.set(envelope.parent_tool_use_id, updated)
          return m
        })

        // Schedule detach of the synthetic child entry. We keep it
        // around briefly so the final assistant text rendered from
        // live state survives long enough for the user to read it
        // before the parent UI falls back to the DB-persisted view.
        const parentToolUseId = envelope.parent_tool_use_id
        const childConnectionId = envelope.child_connection_id
        cancelDetachTimer(parentToolUseId)
        const timer = setTimeout(() => {
          detachTimersRef.current.delete(parentToolUseId)
          releaseChildTranscript(parentToolUseId)
          detachRef.current(childConnectionId)
        }, CHILD_DETACH_GRACE_MS)
        detachTimersRef.current.set(parentToolUseId, timer)
      }
    },
    [bindChildTranscript, cancelDetachTimer, releaseChildTranscript]
  )

  // Single subscription via the provider's fanout. `useAcpEvent` fires for
  // every mapped envelope on both the Tauri firehose and the per-connection
  // attach streams, so the parent-stream delegation events reach us in both
  // desktop and web/server runtimes; non-delegation types are ignored above.
  useAcpEvent(handleEnvelope)

  // Clear any pending detach timers on unmount. The synthetic children are
  // also cleaned up by the connections context's own teardown.
  useEffect(() => {
    const timers = detachTimersRef.current
    const bindings = transcriptBindingsRef.current
    return () => {
      for (const t of timers.values()) clearTimeout(t)
      timers.clear()
      for (const release of bindings.values()) release()
      bindings.clear()
    }
  }, [])

  const findByParentToolUseId = useCallback(
    (id: string): DelegationBinding | undefined => byToolUseId.get(id),
    [byToolUseId]
  )

  const findByChildConversationId = useCallback(
    (id: number): DelegationBinding | undefined => {
      for (const b of byToolUseId.values()) {
        if (b.childConversationId === id) return b
      }
      return undefined
    },
    [byToolUseId]
  )

  const findByTaskId = useCallback(
    (taskId: string): DelegationBinding | undefined => {
      if (!taskId) return undefined
      for (const b of byToolUseId.values()) {
        if (b.taskId === taskId) return b
      }
      return undefined
    },
    [byToolUseId]
  )

  const bindingsForParent = useCallback(
    (parentConnectionId: string): DelegationBinding[] => {
      const out: DelegationBinding[] = []
      if (!parentConnectionId) return out
      // Map order is insertion order: a binding is inserted when its
      // delegation starts (a re-start replaces it in place).
      for (const b of byToolUseId.values()) {
        if (b.parentConnectionId === parentConnectionId) out.push(b)
      }
      return out
    },
    [byToolUseId]
  )

  const value = useMemo(
    () => ({
      findByParentToolUseId,
      findByChildConversationId,
      findByTaskId,
      bindingsForParent,
    }),
    [
      findByParentToolUseId,
      findByChildConversationId,
      findByTaskId,
      bindingsForParent,
    ]
  )

  return (
    <DelegationContext.Provider value={value}>
      {children}
    </DelegationContext.Provider>
  )
}
