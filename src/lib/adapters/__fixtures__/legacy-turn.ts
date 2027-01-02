/**
 * Test and gallery fixtures written as `MessageTurn`s, read as the transcript
 * items the backend now sends — so a fixture keeps describing a turn the way
 * it always did, and the adapter under test only ever sees items.
 *
 * Fixture-only: the canonical family of a native tool name is the backend's
 * decision (`codeg-history/src/canonical.rs`); `FIXTURE_CANONICAL` below is a
 * small stand-in covering the names the fixtures use. Not for product code.
 */

import type {
  AnswerOrigin,
  FileChange,
  Item,
  ItemImage,
  ItemStatus,
  ToolApproval,
  ToolCanonical,
  UserBlock,
} from "@/lib/agent-contract"
import type { ContentBlock, MessageTurn } from "@/lib/types"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import {
  createTimelineAdapter,
  type AdaptedMessage,
  type AdapterMessageText,
} from "../ai-elements-adapter"

const FIXTURE_CANONICAL: Readonly<Record<string, ToolCanonical>> = {
  bash: "shell",
  shell: "shell",
  exec_command: "shell",
  execute: "shell",
  taskoutput: "background",
  taskstop: "background",
  bashoutput: "background",
  killshell: "background",
  write_stdin: "background",
  wait: "background",
  read: "read",
  read_file: "read",
  view_image: "image_view",
  write: "write",
  edit: "edit",
  multiedit: "edit",
  apply_patch: "edit",
  notebookedit: "edit",
  grep: "search",
  glob: "glob",
  ls: "glob",
  webfetch: "web_fetch",
  web_fetch: "web_fetch",
  websearch: "web_search",
  web_search: "web_search",
  todowrite: "todo",
  update_plan: "todo",
  taskcreate: "todo",
  taskupdate: "todo",
  task: "subagent",
  agent: "subagent",
  collab_agent: "subagent",
  enterplanmode: "plan_mode",
  exitplanmode: "plan_mode",
  switch_mode: "plan_mode",
  askuserquestion: "question",
  question: "question",
  skill: "skill",
  monitor: "monitor",
  create_goal: "goal",
  update_goal: "goal",
  get_goal: "goal",
  lsp: "lsp",
  codex_script: "other",
}

const CODEG_TOOL_RE =
  /(?:^|[^a-z0-9])(?:delegate_to_agent|get_delegation_status|cancel_delegation|resume_delegation|steer_delegation|check_user_feedback|get_session_info|task_progress|task_complete|create_automation|create_work_task)$/

/** The family a fixture's native tool name stands for. */
export function fixtureCanonical(name: string): ToolCanonical {
  const lower = name.trim().toLowerCase()
  if (CODEG_TOOL_RE.test(lower)) return "codeg"
  // By Codeg's server: other agents have tools of their own of these names.
  if (
    /codeg-mcp__(?:start_agent|tell_agent|list_agents|stop_agent)$/.test(lower)
  )
    return "codeg"
  if (/(?:^|[^a-z0-9])(?:create_goal|update_goal|get_goal)$/.test(lower)) {
    return "goal"
  }
  if (/^mcp__.+__.+$/.test(lower)) return "mcp"
  return FIXTURE_CANONICAL[lower] ?? "other"
}

function record(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function imagesOf(
  images: readonly { data: string; mime_type: string; uri?: string | null }[]
): ItemImage[] {
  return images.map((image) => ({
    mime_type: image.mime_type,
    data: image.data,
    ...(image.uri ? { uri: image.uri } : {}),
  }))
}

type ToolUseBlock = Extract<ContentBlock, { type: "tool_use" }>
type ToolResultBlock = Extract<ContentBlock, { type: "tool_result" }>

export interface LegacyTurnOptions {
  /** The turn is still being written: a call with no result is running. */
  live?: boolean
  /** Calls still running although their result is in. */
  inProgressToolCallIds?: ReadonlySet<string>
  /** The logical turn the items belong to. */
  turnId?: string
  /** Extra fields for a call's item, by call id (`changes`, `approval`…). */
  callFields?: Readonly<Record<string, Partial<ToolCallFields>>>
}

interface ToolCallFields {
  exit_code: number
  changes: FileChange[]
  kind: Extract<Item, { type: "tool_call" }>["kind"]
  title: string
  approval: Extract<Item, { type: "tool_call" }>["approval"]
}

/** The `codeg.approval` stamp a detail load put on a call, as the call's
 *  approval (`attach_approvals` does the same with the kept record). */
function approvalOf(
  id: string,
  meta: Record<string, unknown> | null
): ToolApproval | null {
  const stamp = record(meta?.["codeg.approval"])
  const kind = /^(allow|reject)_(once|always)$/.exec(
    String(stamp?.option_kind ?? "")
  )
  if (!stamp || !kind) return null
  return {
    request_id: `approval:${id}`,
    label: String(stamp.option_name ?? ""),
    intent: {
      action: kind[1] === "allow" ? "allow" : "reject",
      scope: kind[2] === "once" ? "once" : "always",
    },
    origin: { type: String(stamp.origin) } as AnswerOrigin,
    at: String(stamp.decided_at ?? ""),
  }
}

/** Whether the agent moved the call's process to the background: the
 *  `asyncTasks.backgrounded` marker codex-acp puts on the call. */
function movedToBackground(meta: Record<string, unknown> | null): boolean {
  const air = record(record(meta?.jetbrains)?.air)
  return record(air?.asyncTasks)?.backgrounded === true
}

function callItems(
  use: ToolUseBlock,
  result: ToolResultBlock | undefined,
  id: string,
  opts: LegacyTurnOptions
): Item[] {
  const running =
    opts.inProgressToolCallIds?.has(id) ||
    (!result && opts.live === true) ||
    // The call's own status, when the block has one.
    (!result?.is_error &&
      (use.status === "in_progress" || use.status === "pending"))
  const status: ItemStatus = running
    ? "in_progress"
    : result?.is_error
      ? "failed"
      : "completed"
  const meta = record(use.meta)
  const common = { turn_id: opts.turnId }

  // A compaction is a frame no item models.
  if (meta && "contextCompaction" in meta) {
    return [
      {
        ...common,
        id,
        status,
        type: "unmodelled",
        frame: "context_compaction",
        payload: {
          input: use.input_preview,
          meta,
          output: result?.output_preview ?? null,
        },
      },
    ]
  }

  const extra = opts.callFields?.[id] ?? {}
  const approval = approvalOf(id, meta)
  const call: Item = {
    ...common,
    id,
    status,
    type: "tool_call",
    name: use.tool_name,
    canonical: fixtureCanonical(use.tool_name),
    ...(use.input_preview != null ? { input: use.input_preview } : {}),
    ...(result?.output_preview != null
      ? { output: result.output_preview }
      : {}),
    ...(result?.images && result.images.length > 0
      ? { images: imagesOf(result.images) }
      : {}),
    ...(typeof result?.exit_code === "number"
      ? { exit_code: result.exit_code }
      : {}),
    ...(approval ? { approval } : {}),
    ...extra,
  }
  const out: Item[] = [call]

  const delegation = record(meta?.["codeg.delegation"])
  if (delegation && typeof delegation.task_id === "string") {
    const state = String(delegation.status ?? "")
    out.push({
      ...common,
      id: `${id}:delegation`,
      parent_id: id,
      status:
        state === "running" || state === "pending"
          ? "in_progress"
          : state === "failed" || state === "err"
            ? "failed"
            : "completed",
      type: "delegation",
      task_id: delegation.task_id,
      ...(typeof delegation.child_conversation_id === "number"
        ? { child_conversation_id: delegation.child_conversation_id }
        : {}),
      ...(typeof delegation.child_connection_id === "string"
        ? { child_connection_id: delegation.child_connection_id }
        : {}),
      ...(typeof delegation.task_preview === "string"
        ? { preview: delegation.task_preview }
        : {}),
    })
  }

  // What says so in the transcript is the task the call left running.
  if (running && movedToBackground(meta)) {
    out.push({
      ...common,
      id: `${id}:background`,
      status: "in_progress",
      type: "background_task",
      task_id: `bg-${id}`,
      kind: "shell",
      name: use.tool_name,
      tool_call: id,
    })
  }

  const stats = result?.agent_stats
  if (stats) {
    out.push({
      ...common,
      id: `${id}:subagent`,
      parent_id: id,
      status,
      type: "subagent",
      ...(stats.agent_type ? { agent: stats.agent_type } : {}),
      ...(stats.child_session_id
        ? { child_session_id: stats.child_session_id }
        : {}),
      ...(typeof stats.total_duration_ms === "number"
        ? { duration_ms: stats.total_duration_ms }
        : {}),
    })
    ;(stats.tool_calls ?? []).forEach((child, i) => {
      out.push({
        ...common,
        id: `${id}:child-${i}`,
        parent_id: id,
        status: child.is_error ? "failed" : "completed",
        type: "tool_call",
        name: child.tool_name,
        canonical: fixtureCanonical(child.tool_name),
        ...(child.input_preview != null ? { input: child.input_preview } : {}),
        ...(child.output_preview != null
          ? { output: child.output_preview }
          : {}),
      })
    })
  }
  return out
}

/** One fixture turn as the items the transcript holds for it. */
export function itemsOfLegacyTurn(
  turn: MessageTurn,
  opts: LegacyTurnOptions = {}
): Item[] {
  const common = { turn_id: opts.turnId, at: turn.timestamp }
  if (turn.role === "user") {
    const content: UserBlock[] = []
    for (const block of turn.blocks) {
      if (block.type === "text") {
        content.push({ type: "text", text: block.text })
      }
      if (block.type === "image") {
        content.push({
          type: "image",
          data: block.data,
          mime_type: block.mime_type,
          ...(block.uri ? { uri: block.uri } : {}),
        })
      }
    }
    return [
      {
        ...common,
        id: turn.id,
        status: "completed",
        type: "user_message",
        source: "prompt",
        content,
      },
    ]
  }

  const results = new Map<string, ToolResultBlock>()
  for (const block of turn.blocks) {
    if (block.type === "tool_result" && block.tool_use_id) {
      results.set(block.tool_use_id, block)
    }
  }
  const settled: ItemStatus = opts.live ? "in_progress" : "completed"
  const items: Item[] = []
  turn.blocks.forEach((block, index) => {
    const id = `${turn.id}-${index}`
    switch (block.type) {
      case "text":
        items.push({
          ...common,
          id,
          status: settled,
          type: "assistant_text",
          text: block.text,
        })
        return
      case "thinking":
        items.push({
          ...common,
          id,
          status: settled,
          type: "reasoning",
          text: block.text,
        })
        return
      case "tool_use": {
        const callId = block.tool_use_id ?? id
        items.push(
          ...callItems(
            block,
            block.tool_use_id ? results.get(block.tool_use_id) : undefined,
            callId,
            opts
          ).map((item) => ({ ...item, at: turn.timestamp }))
        )
        return
      }
      case "plan":
        items.push({
          ...common,
          id,
          status: settled,
          type: "todo",
          entries: block.entries.map((entry) => ({
            content: entry.content,
            status:
              entry.status === "completed" || entry.status === "in_progress"
                ? entry.status
                : "pending",
          })),
        })
        return
      case "image_generation":
        items.push({
          ...common,
          id,
          status:
            block.status === "failed"
              ? "failed"
              : block.status === "in_progress" || block.status === "pending"
                ? "in_progress"
                : "completed",
          type: "image_generation",
          ...(block.revised_prompt ? { prompt: block.revised_prompt } : {}),
          ...(block.image ? { images: imagesOf([block.image]) } : {}),
        })
        return
      case "turn_error":
        items.push({
          ...common,
          id,
          status: "completed",
          type: "error",
          failure: { class: "other", message: block.message },
        })
        return
      default:
        return
    }
  })
  return items
}

/** Fixture turns as one transcript view. */
export function viewOfLegacyTurns(
  turns: readonly MessageTurn[],
  opts: LegacyTurnOptions = {}
): TimelineTurnView {
  return {
    key: opts.turnId ?? `pre:${turns[0]?.id ?? "empty"}`,
    turn: opts.turnId ? { turn_id: opts.turnId, attempt: 1 } : null,
    items: turns.flatMap((turn) => itemsOfLegacyTurn(turn, opts)),
    live: opts.live === true,
  }
}

/**
 * A fixture turn adapted as the one message it used to be: its items'
 * messages, their parts in order, under the turn's id and role. `live` and
 * `inProgress` say which calls still run, as the old adapter's arguments did.
 */
export function adaptLegacyTurn(
  turn: MessageTurn,
  text: AdapterMessageText,
  live = false,
  inProgress?: ReadonlySet<string>
): AdaptedMessage {
  const opts: LegacyTurnOptions = { live, inProgressToolCallIds: inProgress }
  const messages = createTimelineAdapter().adapt(
    viewOfLegacyTurns([turn], opts),
    { text }
  )
  const first = messages.find((message) => message.role !== "system")
  return {
    ...(first ?? { role: turn.role, timestamp: turn.timestamp }),
    id: turn.id,
    role: turn.role,
    content: messages.flatMap((message) => message.content),
  }
}
