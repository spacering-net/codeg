"use client"

/**
 * The live sub-agent behind a `get_delegation_status` row: whether this window
 * holds its connection, what it is parked on right now, and until when a usage
 * limit holds it.
 *
 * A status poll returns a SNAPSHOT — "running, awaiting your decision" at the
 * moment of the check — while the decision itself lives on the sub-agent's own
 * conversation as its open requests. Reading those is what lets the row offer
 * the prompt where it says "awaiting approval" (#973), and drop the claim once
 * the prompt is answered instead of repeating a stale poll until the next one.
 *
 * The task id is resolved through `DelegationProvider`'s workspace-wide
 * bindings, so it is only looked up once the backend has vouched for it
 * (`DelegationTaskRow.runningConfirmed`): a poll's `task_ids` are arguments the
 * model wrote, and another conversation's id must not pull that conversation's
 * sub-agent into this one.
 *
 * Tolerates rendering outside the providers — then there is no live state and
 * the row is exactly what the poll said.
 */

import { useCallback, useMemo, useSyncExternalStore } from "react"

import {
  useOptionalConnectionStore,
  type ConnectionState,
} from "@/contexts/acp-connections-context"
import { useOptionalDelegation } from "@/contexts/delegation-context"
import { usePausedUntil } from "@/hooks/use-paused-until"
import type { AgentRequest } from "@/lib/agent-contract"
import { blockingPrompts, type BlockingPrompts } from "@/lib/blocking-prompts"
import type { AgentType } from "@/lib/types"
import { selectOpenRequests } from "@/stores/conversation-runtime/selectors"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

export interface DelegationTaskLive {
  /** The sub-agent's connection — what every answer is routed through. */
  childConnectionId: string | null
  agentType: AgentType | null
  /** What the running sub-agent is parked on right now, if anything. */
  prompts: BlockingPrompts | null
  /** This window KNOWS the sub-agent is not waiting on the user: it holds the
   *  running sub-agent, its transcript is loaded and has no open request, or
   *  the delegation has ended. `false` also when nothing is known — not
   *  attached, or its transcript not loaded yet — then only the polls
   *  speak. */
  notWaiting: boolean
  /** When the running sub-agent, stopped by a usage limit, goes on by
   *  itself. */
  pausedUntil: string | null
}

const NO_SUBSCRIPTION = () => () => {}
const NO_REQUESTS: AgentRequest[] = []

export function useDelegationTaskLive(
  taskId: string | null,
  runningConfirmed: boolean
): DelegationTaskLive {
  const delegation = useOptionalDelegation()
  const binding =
    taskId && runningConfirmed ? delegation?.findByTaskId(taskId) : undefined
  const childConnectionId = binding?.childConnectionId ?? null

  const store = useOptionalConnectionStore()
  const subscribe = useCallback(
    (cb: () => void) =>
      store && childConnectionId
        ? store.subscribeKey(childConnectionId, cb)
        : NO_SUBSCRIPTION(),
    [store, childConnectionId]
  )
  const getSnapshot = useCallback(
    (): ConnectionState | undefined =>
      store && childConnectionId
        ? store.getConnection(childConnectionId)
        : undefined,
    [store, childConnectionId]
  )
  const conn = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)

  // Only a running delegation asks anything: once it has ended, whatever its
  // conversation still lists in the moments before it is released is moot.
  // Kept while the open requests are the same list, as the store keeps it
  // across the conversation's other updates: a new value re-renders the
  // prompt cards the row hands it to.
  const running = binding?.status === "running"
  const childConversationId = binding?.childConversationId ?? null
  const openRequests = useConversationRuntimeStore((state) =>
    childConversationId != null
      ? selectOpenRequests(state, childConversationId)
      : NO_REQUESTS
  )
  // Whether the child's transcript is loaded at all: until its snapshot is
  // in, "no open request" means "not known yet", not "nothing asked" — a
  // child attached while parked on a request has it only in the snapshot.
  const transcriptLoaded = useConversationRuntimeStore(
    (state) =>
      childConversationId != null &&
      state.byConversationId.get(childConversationId)?.transcript != null
  )
  const prompts = useMemo(
    () => (running ? blockingPrompts(openRequests, childConversationId) : null),
    [running, openRequests, childConversationId]
  )
  const pausedUntil = usePausedUntil(running ? childConversationId : null)
  return {
    childConnectionId,
    agentType: conn?.agentType ?? binding?.agentType ?? null,
    prompts,
    notWaiting:
      binding != null &&
      (!running || (conn != null && transcriptLoaded && prompts == null)),
    pausedUntil,
  }
}
