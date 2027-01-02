"use client"

/**
 * What a delegation card shows — agent, task, status, child conversation —
 * read off a `delegate_to_agent` call and what was stored with it: the
 * persisted `meta["codeg.delegation"]`, then its input and output. For
 * conversations from before `start_agent`: none of it runs any more.
 */

import { useMemo } from "react"

import { type AgentType } from "@/lib/types"
import type { ToolCallState } from "@/lib/adapters/ai-elements-adapter"
import {
  parseDelegateTaskId,
  parseDelegationMeta,
  parseInput,
  parseToolOutput,
  resolveDelegationStatus,
  type DelegationCardStatus,
  type ParsedToolOutput,
} from "@/lib/delegation-card"
import { taskEnding, type StatusReport } from "@/lib/delegation-status"

/** The raw inputs a `delegate_to_agent` tool call carries: what the delegation
 *  row reads off its call, and what the message navigator lists it by. */
export interface DelegationCardSource {
  parentToolUseId: string
  input?: string | null
  output?: string | null
  errorText?: string | null
  state?: ToolCallState
  meta?: Record<string, unknown> | null
  /** The task a `resume_delegation` names in its arguments: what such a card
   *  is about, its own call being no sub-agent's. */
  taskIdHint?: string | null
  /** The newest `get_delegation_status` report on this task that came after
   *  the call (the timeline hands it over): how the task ended, when no stored
   *  meta says. */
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
  childConversationId: number | null
  /** False when the call says neither an agent nor a task: nothing useful to
   *  draw. Callers render null. */
  hasModel: boolean
}

export function useDelegationCardModel(
  source: DelegationCardSource
): DelegationCardModel {
  const { input, output, errorText, state, meta, taskIdHint, laterReport } =
    source

  const parsed = useMemo(() => parseInput(input), [input])
  const parsedMeta = useMemo(() => parseDelegationMeta(meta), [meta])
  const taskId = useMemo(
    () => parseDelegateTaskId(output, errorText),
    [output, errorText]
  )

  // The hand-over's result: an ack (kind:"ack") while the child ran on, a
  // terminal kind:"outcome" for one that was done at once.
  const toolOutput = useMemo<ParsedToolOutput | null>(() => {
    if (errorText) {
      const parsedErr = parseToolOutput(errorText, true)
      if (parsedErr) return parsedErr
    }
    return parseToolOutput(output)
  }, [output, errorText])

  const childConversationId =
    parsedMeta?.childConversationId ?? toolOutput?.childConversationId ?? null

  // The assistant the task ran as: the call's own `assistant_id` → the report
  // → the meta. Its name comes from the same places, bar the call (which
  // carries none).
  const assistantId =
    parsed.assistantId ??
    toolOutput?.assistantId ??
    parsedMeta?.assistantId ??
    null
  const assistantName =
    toolOutput?.assistantName ?? parsedMeta?.assistantName ?? null
  const botUid =
    parsed.botUid ?? toolOutput?.botUid ?? parsedMeta?.botUid ?? null

  // The call's own `agent_type` argument → the report's `agent_type` → the
  // meta injected from the child's row. The last two are what a
  // `resume_delegation` card runs on: its arguments name a task, never an
  // agent. A call that names an assistant skips its own `agent_type`: the
  // assistant decided, so a host that filled it in anyway must not paint the
  // wrong agent.
  const agentType: AgentType | null =
    (assistantId === null && botUid === null ? parsed.agentType : null) ??
    toolOutput?.agentType ??
    parsedMeta?.agentType ??
    null
  const identity = useMemo<DelegationIdentity>(
    () => ({ agentType, assistantId, assistantName, botUid }),
    [agentType, assistantId, assistantName, botUid]
  )
  const ended = useMemo(() => taskEnding(laterReport), [laterReport])
  const status = resolveDelegationStatus({
    parsedMeta,
    toolOutput,
    state,
    errorText,
    ended,
  })
  // The report is the only source for a call refused before any delegation
  // started: no meta.
  const errorCode =
    parsedMeta?.errorCode ??
    toolOutput?.errorCode ??
    ended?.errorCode ??
    undefined

  return {
    agentType,
    identity,
    // Parsed raw_input first (full text on hosts that carry it), then the
    // meta: the only source on hosts whose announcements never carry
    // arguments (Cursor).
    task: parsed.task ?? parsedMeta?.task ?? null,
    taskId: taskId ?? taskIdHint ?? parsedMeta?.taskId ?? null,
    status,
    errorCode,
    childConversationId,
    // The meta alone is proof enough of a delegation (Cursor's persisted shape
    // has an empty raw_input), and so is a report that named the child.
    hasModel: Boolean(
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
