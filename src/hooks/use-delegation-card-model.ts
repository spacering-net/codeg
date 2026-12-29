"use client"

/**
 * Resolves a unified "delegation card model" — agent type, task, status,
 * child ids — from a `delegate_to_agent` tool call, in priority order:
 *   live `DelegationContext` binding → persisted `meta["codeg.delegation"]`
 *   → parsed tool input/output. The same model drives the timeline's
 *   delegation and resumed-delegation rows and the top-right
 *   `SubAgentOverlay`, so they never disagree on what a sub-agent is doing.
 *
 * Pure parsing lives in `@/lib/delegation-card`; this hook adds the four
 * React-state reads it can't do on its own: the live binding
 * (`useDelegatedSubSession`), whether the child connection is parked on a
 * decision (so the card can badge "waiting"), whether it has replied and only
 * a command it started still runs ("replied"), and until when a usage limit
 * holds the child.
 */

import { useMemo } from "react"

import { type AgentType } from "@/lib/types"
import type { ToolCallState } from "@/lib/adapters/ai-elements-adapter"
import { useOptionalDelegation } from "@/contexts/delegation-context"
import { useDelegatedSubSession } from "@/hooks/use-delegated-sub-session"
import { usePausedUntil } from "@/hooks/use-paused-until"
import {
  selectOpenRequests,
  selectTimelineView,
} from "@/stores/conversation-runtime/selectors"
import type { ConversationRuntimeState } from "@/stores/conversation-runtime/shape"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"
import {
  isAffirmedResume,
  parseDelegateTaskId,
  parseDelegationMeta,
  parseInput,
  parseToolOutput,
  resolveDelegationStatus,
  type DelegationCardStatus,
  type ParsedToolOutput,
} from "@/lib/delegation-card"
import { taskEnding, type StatusReport } from "@/lib/delegation-status"
import { transcriptBackgroundTasks } from "@/lib/live-runs"

/** The raw inputs a `delegate_to_agent` tool call carries — what the
 *  delegation row reads off its call, and the shape `SubAgentOverlay`
 *  extracts from the last assistant turn's tool-call parts. */
export interface DelegationCardSource {
  parentToolUseId: string
  input?: string | null
  output?: string | null
  errorText?: string | null
  state?: ToolCallState
  meta?: Record<string, unknown> | null
  /**
   * A broker task id to resolve the live binding by when `parentToolUseId`
   * matches none. Set by `DelegationResumeRow`: a resume re-binds the child
   * to the ORIGINAL `delegate_to_agent` call's tool_use_id, so the resume
   * call's own id is never a binding key — the task id in its arguments is.
   */
  taskIdHint?: string | null
  /**
   * The newest `get_delegation_status` report on this task that came after the
   * call (the timeline hands it over): how the task ended, when no live binding
   * or stored meta says.
   */
  laterReport?: StatusReport | null
}

/**
 * Who a delegation card shows as running the task: an assistant (with the
 * agent it ran on, when known) or a bare agent. Resolved once here and handed
 * whole to every surface that draws it (`DelegationIdentityAvatar` /
 * `DelegationIdentityName`), so none can fall back to the bare agent.
 */
export interface DelegationIdentity {
  /** The agent that runs (ran) the task. For an assistant, taken only from the
   *  backend's own evidence — never from the call's `agent_type` argument,
   *  which the backend ignores — so it stays null until that arrives. */
  agentType: AgentType | null
  assistantId: number | null
  /** The assistant's name when the delegation started: the fallback for a row
   *  the assistants store does not hold. */
  assistantName: string | null
  /** The owner's assistant it ran as (its uid), looked up on the roster;
   *  with it, `assistantId` is that assistant's row. Null for a plain agent
   *  delegation and for one from before them (then `assistantId` is the
   *  collaboration settings' assistant). */
  botUid: string | null
}

export interface DelegationCardModel {
  agentType: AgentType | null
  identity: DelegationIdentity
  task: string | null
  taskId: string | null
  status: DelegationCardStatus
  errorCode: string | undefined
  /** When the sub-agent, stopped by a usage limit, goes on by itself; its
   *  status is "running" then. */
  pausedUntil: string | null
  childConversationId: number | null
  childConnectionId: string | null
  /** False when there's no live binding and the input parsed to neither an
   *  agent type nor a task — nothing useful to draw. Callers render null. */
  hasModel: boolean
}

/** Whether a conversation's agent has ended its turn while a command it
 *  started still runs. */
function commandOutlivesReply(
  runtime: ConversationRuntimeState,
  conversationId: number
): boolean {
  const transcript = runtime.byConversationId.get(conversationId)?.transcript
  // A history's open item says nothing about now.
  if (!transcript || transcript.connectionId === null) return false
  const last = transcript.turns[transcript.turns.length - 1]
  if (last?.stop_reason !== "end_turn") return false
  return transcriptBackgroundTasks(
    selectTimelineView(runtime, conversationId)
  ).some((task) => task.task_type === "shell" || task.task_type === "monitor")
}

export function useDelegationCardModel(
  source: DelegationCardSource
): DelegationCardModel {
  const {
    parentToolUseId,
    input,
    output,
    errorText,
    state,
    meta,
    taskIdHint,
    laterReport,
  } = source

  const parsed = useMemo(() => parseInput(input), [input])
  const parsedMeta = useMemo(() => parseDelegationMeta(meta), [meta])
  const taskId = useMemo(
    () => parseDelegateTaskId(output, errorText),
    [output, errorText]
  )

  // The live binding only (agent type, status, child ids). The child's output
  // is viewed via "查看会话" (SubAgentSessionDialog).
  const { binding: matchedBinding } = useDelegatedSubSession(parentToolUseId, {
    fallbackTaskId: taskIdHint,
  })

  // Parse the parent `delegate_to_agent` tool output once. Under async this is
  // a running *ack* (kind:"ack") while the child runs; a terminal kind:"outcome"
  // only for a fast-complete or a legacy synchronous result. Used purely to
  // derive the status badge and the child id for synthetic-id cards.
  const toolOutput = useMemo<ParsedToolOutput | null>(() => {
    if (errorText) {
      const parsedErr = parseToolOutput(errorText, true)
      if (parsedErr) return parsedErr
    }
    return parseToolOutput(output)
  }, [output, errorText])

  // A `taskIdHint` match must be CORROBORATED before it is trusted.
  //
  // `findByTaskId` scans the whole workspace's bindings — `DelegationProvider`
  // is mounted once in `app/workspace/layout.tsx`, above every conversation —
  // and a task id is just an argument the model wrote. Hand it another
  // conversation's id and the backend correctly refuses (`unknown_report`,
  // which names no agent and no child), but an unguarded lookup would still
  // find that conversation's binding and paint its agent, its task text and an
  // "open conversation" button into this one.
  //
  // So a task-id match is only an ENRICHMENT of a card this call's own
  // evidence already identifies. Two things can supply that evidence, and a
  // host that keeps the structured report gives the first:
  //   1. the report or the injected meta names the SAME child conversation
  //      (`broker.rs::resume_ack` carries `child_conversation_id`);
  //   2. failing that, the result AFFIRMS this resume in words. Hosts that
  //      drop `structuredContent` (OpenCode) leave only the message text, so
  //      requiring a child id would reject every binding forever and the live
  //      resumed card would never track its child. "Delegation resumed" still
  //      separates a real resume from `unknown_report`'s "Unknown task id",
  //      which is what a foreign id lands on.
  // A direct `parentToolUseId` hit needs none of this: that id is the binding
  // key itself, not a value the model chose.
  const binding = useMemo(() => {
    if (!matchedBinding) return undefined
    if (matchedBinding.parentToolUseId === parentToolUseId)
      return matchedBinding
    const named =
      toolOutput?.childConversationId ?? parsedMeta?.childConversationId
    if (named != null) {
      return named === matchedBinding.childConversationId
        ? matchedBinding
        : undefined
    }
    return isAffirmedResume(output, errorText) ? matchedBinding : undefined
  }, [
    matchedBinding,
    parentToolUseId,
    toolOutput,
    parsedMeta,
    output,
    errorText,
  ])

  // Resolution order: live binding → persisted snapshot meta → the broker's
  // ack output (the synthetic-id path that emits no binding/meta).
  const childConversationId =
    binding?.childConversationId ??
    parsedMeta?.childConversationId ??
    toolOutput?.childConversationId ??
    null

  // Parked on ANY decision — an open request of any kind — as the backend's
  // `blocked_on` and the `get_delegation_status` row count it.
  const childAwaitingUser = useConversationRuntimeStore(
    (runtime) =>
      childConversationId != null &&
      selectOpenRequests(runtime, childConversationId).length > 0
  )

  // The assistant the task runs as: the live binding → the call's own
  // `assistant_id` → the broker report → the historical meta. Its name comes
  // from the same places, bar the call (which carries none).
  const assistantId =
    binding?.assistantId ??
    parsed.assistantId ??
    toolOutput?.assistantId ??
    parsedMeta?.assistantId ??
    null
  const assistantName =
    binding?.assistantName ??
    toolOutput?.assistantName ??
    parsedMeta?.assistantName ??
    null
  const botUid =
    binding?.botUid ??
    parsed.botUid ??
    toolOutput?.botUid ??
    parsedMeta?.botUid ??
    null

  // Live binding → the call's own `agent_type` argument → the broker report's
  // `agent_type` → the historical meta injected from the child's DB row. The
  // last two are what a `resume_delegation` card runs on: its arguments name a
  // task, never an agent. A call that names an assistant skips its own
  // `agent_type`: the backend ignores it (the assistant decides), so a host
  // that fills it in anyway must not paint the wrong agent.
  const agentType: AgentType | null =
    binding?.agentType ??
    (assistantId === null && botUid === null ? parsed.agentType : null) ??
    toolOutput?.agentType ??
    parsedMeta?.agentType ??
    null
  const identity = useMemo<DelegationIdentity>(
    () => ({ agentType, assistantId, assistantName, botUid }),
    [agentType, assistantId, assistantName, botUid]
  )
  const ended = useMemo(() => taskEnding(laterReport), [laterReport])
  const resolved = resolveDelegationStatus({
    binding,
    parsedMeta,
    toolOutput,
    state,
    errorText,
    childAwaitingUser,
    ended,
  })
  // A restart leaves the record of a child that waits looking canceled, but
  // it goes on.
  const pausedUntil = usePausedUntil(
    resolved === "ok" || resolved === "waiting" ? null : childConversationId
  )
  const status = pausedUntil ? "running" : resolved
  const replied = useConversationRuntimeStore(
    (runtime) =>
      status === "running" &&
      !pausedUntil &&
      childConversationId != null &&
      commandOutlivesReply(runtime, childConversationId)
  )
  // What is read back from the saved conversation names the child but not the
  // connection it runs on; while it runs, its live binding does. Its status is
  // not taken from there: a binding whose end was missed stays running.
  const delegations = useOptionalDelegation()
  const runningChild =
    childConversationId !== null &&
    (status === "running" || status === "waiting")
      ? delegations?.findByChildConversationId(childConversationId)
      : undefined
  const childConnectionId =
    binding?.childConnectionId ??
    parsedMeta?.childConnectionId ??
    runningChild?.childConnectionId ??
    null
  // The report is the only source for a call refused before any delegation
  // started (`assistant_not_found`, the companion's local refusals): no
  // binding, no meta.
  const reportedError =
    binding?.errorCode ??
    parsedMeta?.errorCode ??
    toolOutput?.errorCode ??
    ended?.errorCode ??
    undefined
  const errorCode = pausedUntil ? undefined : reportedError

  return {
    agentType,
    identity,
    // Parsed raw_input first (full text on hosts that carry it), then the
    // live binding's preview, then the broker meta — the latter two are the
    // only sources on hosts whose announcements never carry arguments
    // (Cursor), covering live / refresh-mid-run / persisted respectively.
    task: parsed.task ?? binding?.task ?? parsedMeta?.task ?? null,
    taskId:
      taskId ?? taskIdHint ?? binding?.taskId ?? parsedMeta?.taskId ?? null,
    status: replied ? "replied" : status,
    errorCode,
    pausedUntil,
    childConversationId,
    childConnectionId,
    // Broker-stamped meta alone is proof enough of a delegation — the
    // persisted Cursor shape has empty raw_input and no live binding. So is a
    // report that named the child: a persisted `resume_delegation` result has
    // no binding and no meta until the DB injection runs, but its
    // `agent_type` / `child_conversation_id` already identify the sub-agent.
    hasModel: Boolean(
      binding ||
      parsed.agentType ||
      parsed.assistantId ||
      parsed.botUid ||
      parsed.task ||
      parsedMeta ||
      toolOutput?.agentType ||
      toolOutput?.childConversationId != null
    ),
  }
}
