import { type Failure, normalizeFailure } from "./failure"
import { isRecord, oneOf } from "./guards"
import type { ItemId, RequestId, Timestamp, TurnId } from "./ids"
import type { AgentInstanceId } from "./instance"
import type { MoveMethod, MoveReason } from "./moves"
import {
  type AnswerOrigin,
  type OptionIntent,
  parseAnswerOrigin,
} from "./request"
import { OUT_REASONS, type OutReason } from "./source"

/** The most an `unmodelled` item keeps of a native frame, in JSON bytes. */
export const UNMODELLED_PAYLOAD_CAP = 16 * 1024

/** One transcript item: the common fields plus its body, side by side. */
export type Item = ItemCommon & ItemBody

interface ItemCommon {
  id: ItemId
  turn_id?: TurnId
  /** The item this one nests under (a subagent's tool call, …). */
  parent_id?: ItemId
  status: ItemStatus
  at?: Timestamp
}

/** `retracted` removes the item and its dependents. */
export type ItemStatus =
  | "pending"
  | "in_progress"
  | "completed"
  | "failed"
  | "cancelled"
  | "retracted"

/**
 * What an item is. Open: an unknown `type` reads as `"unknown"`. A `plan` is
 * markdown; a `todo` list is replaced whole on every update; an `error` is a
 * failure shown in the transcript.
 */
export type ItemBody =
  | UserMessageBody
  | { type: "assistant_text"; text: string }
  | { type: "reasoning"; text: string }
  | ToolCallBody
  | { type: "plan"; text: string }
  | { type: "todo"; entries: TodoEntry[] }
  | { type: "image_generation"; prompt?: string; images?: ItemImage[] }
  | SubagentBody
  | BackgroundTaskBody
  | DelegationBody
  | NoticeBody
  | { type: "error"; failure: Failure }
  | SegmentBoundaryBody
  | UnmodelledBody
  | { type: "unknown" }

export type ItemType = ItemBody["type"]

export const ITEM_TYPES = [
  "user_message",
  "assistant_text",
  "reasoning",
  "tool_call",
  "plan",
  "todo",
  "image_generation",
  "subagent",
  "background_task",
  "delegation",
  "notice",
  "error",
  "segment_boundary",
  "unmodelled",
  "unknown",
] as const satisfies readonly ItemType[]

export interface UserMessageBody {
  type: "user_message"
  source: UserMessageSource
  content: UserBlock[]
  /** The dispatch that delivered it, for prompts and steers Codeg sent. Of a
   *  `"collab"` message it is there in history as well, and names the
   *  delivery. */
  op_id?: string
}

/**
 * Where a user message came from. `"collab"`: a message between agents,
 * Codeg's word to one, or the user's answer to its question; the text tags
 * what each part is and who sent it. Open: unknown reads as `"unknown"`.
 */
export const USER_MESSAGE_SOURCES = [
  "prompt",
  "steer",
  "rewritten",
  "agent",
  "peer",
  "collab",
  "unknown",
] as const
export type UserMessageSource = (typeof USER_MESSAGE_SOURCES)[number]

export type UserBlock =
  | { type: "text"; text: string }
  | { type: "image"; data: string; mime_type: string; uri?: string }

export interface ToolCallBody extends ToolCall {
  type: "tool_call"
}

/** A tool call; the item's `status` is the call's status. */
export interface ToolCall {
  /** The tool's native name (`Bash`, `exec_command`, `mcp__srv__tool`). */
  name: string
  /** The family the UI renders it as; the frontend branches only on this. */
  canonical: ToolCanonical
  title?: string
  kind?: ToolKind
  /** The structured arguments, once complete. */
  input?: unknown
  /** The raw arguments while they stream. */
  input_streaming?: string
  output?: string
  images?: ItemImage[]
  exit_code?: number
  changes?: FileChange[]
  terminal_ref?: string
  locations?: ToolLocation[]
  /** The latest approval asked for this call. */
  approval?: ToolApproval
  /** The subagent item this call started. */
  subagent_ref?: ItemId
  /** Driver-private leftovers. The frontend never reads it. */
  extra?: unknown
}

/** The tool families the UI renders. Open: unknown reads as `"other"`. */
export const TOOL_CANONICALS = [
  "shell",
  "background",
  "read",
  "write",
  "edit",
  "search",
  "glob",
  "web_fetch",
  "web_search",
  "todo",
  "subagent",
  "plan_mode",
  "question",
  "skill",
  "monitor",
  "image_view",
  "goal",
  "lsp",
  "codeg",
  "mcp",
  "other",
] as const
export type ToolCanonical = (typeof TOOL_CANONICALS)[number]

/** The ACP tool kinds. Open: unknown reads as `"other"`. */
export const TOOL_KINDS = [
  "read",
  "edit",
  "delete",
  "move",
  "search",
  "execute",
  "think",
  "fetch",
  "switch_mode",
  "other",
] as const
export type ToolKind = (typeof TOOL_KINDS)[number]

/** One file a tool call changes. */
export interface FileChange {
  op: "add" | "update" | "delete" | "move"
  path: string
  /** The old path of a move. */
  from_path?: string
  /** The whole file before / after, when the agent sent it. */
  old?: string
  new?: string
  hunks?: DiffHunk[]
  /** A unified diff, when that is all the agent sent. */
  unified?: string
}

/** One diff hunk; each line keeps its `' '`, `'+'` or `'-'` prefix. */
export interface DiffHunk {
  old_start: number
  old_lines: number
  new_start: number
  new_lines: number
  lines: string[]
}

/** Rust `Location`, renamed so it doesn't shadow the DOM `Location`. */
export interface ToolLocation {
  path: string
  line?: number
}

/** A tool call's latest approval and, once answered, the choice. */
export interface ToolApproval {
  request_id: RequestId
  option_id?: string
  label?: string
  intent?: OptionIntent
  origin?: AnswerOrigin
  at?: Timestamp
}

/** Rust `Image`, renamed so it doesn't shadow the DOM `Image`. */
export interface ItemImage {
  mime_type: string
  /** Inline base64. */
  data?: string
  uri?: string
}

export interface TodoEntry {
  content: string
  status: "pending" | "in_progress" | "completed"
}

/** A native subagent; its items nest under it through `parent_id`. */
export interface SubagentBody {
  type: "subagent"
  child_session_id?: string
  title?: string
  /** The native subagent type (`Explore`, `worker`, …). */
  agent?: string
  /** How long its run took, where the agent reports it. */
  duration_ms?: number
  /** How far it is, where the agent reports it; only while it runs. */
  progress?: SubagentProgress
}

/** How far a running subagent is. Live only: history has no record of it. */
export interface SubagentProgress {
  tool_calls?: number
  turns?: number
  duration_ms?: number
  /** How much of its context window is used, 0 to 100. */
  context_percent?: number
}

/** Work the agent left running; running = `in_progress`. */
export interface BackgroundTaskBody {
  type: "background_task"
  task_id: string
  kind: BackgroundTaskKind
  name: string
  description?: string
  /** Whether `stop_task` is offered for it. */
  can_stop?: boolean
  summary?: string
  output_path?: string
  /** The tool call that started it. */
  tool_call?: ItemId
  phase?: string
  current_agent?: string
  last_tool?: string
}

/** Open: unknown reads as `"other"`. */
export const BACKGROUND_TASK_KINDS = [
  "shell",
  "monitor",
  "workflow",
  "agent",
  "turn",
  "other",
] as const
export type BackgroundTaskKind = (typeof BACKGROUND_TASK_KINDS)[number]

/** A Codeg delegation: a child conversation. */
export interface DelegationBody {
  type: "delegation"
  task_id: string
  child_conversation_id?: number
  child_connection_id?: string
  agent?: AgentInstanceId
  preview?: string
  assistant_id?: number
  assistant_name?: string
}

/** Something to tell the user that isn't the agent's reply. */
export interface NoticeBody {
  type: "notice"
  severity: "info" | "warning" | "error"
  /** The text as is; the fallback when `code` is absent or unknown. */
  text: string
  detail?: string
  /** Codeg's own notices, localized from `code` and `params`. */
  code?: NoticeCode
  params?: Record<string, string>
}

/**
 * Codeg's own notices and their `params`. Open: unknown reads as `"other"`.
 * - `not_switched`: the conversation couldn't go on with the source `to` and
 *   stayed where it was, though nobody asked for that; `error` says why.
 * - `not_kept_whole`: all of the conversation was to go along to the source
 *   `to`, and only the latest did.
 * - `requests_withdrawn`: `count`.
 * - `background_work_stopped`: `tasks` (newline-separated names).
 * - `folder_config_skipped`: `path`.
 * - `shared_folder_repaired`: `moved` (newline-separated paths).
 * - `agent_restarted`: `instance`, whose process didn't respond to a stop, and
 *   `count` when background tasks ended with it.
 * - `stop_waiting`: `instance`, which hasn't answered a stop yet: the turn
 *   stays open until it ends, and what is sent meanwhile waits for it.
 * - `request_declined`: `instance` asked for something this version of Codeg
 *   doesn't know, which it calls `name`, and Codeg declined it.
 * - `history_unreadable`: a session the conversation has left can't be read any
 *   more, so what was said there is missing from here.
 */
export const NOTICE_CODES = [
  "not_switched",
  "not_kept_whole",
  "requests_withdrawn",
  "background_work_stopped",
  "folder_config_skipped",
  "shared_folder_repaired",
  "agent_restarted",
  "stop_waiting",
  "request_declined",
  "history_unreadable",
  "other",
] as const
export type NoticeCode = (typeof NOTICE_CODES)[number]

/** The conversation changed instance here, or its session. */
export interface SegmentBoundaryBody {
  type: "segment_boundary"
  from_instance: AgentInstanceId
  to_instance: AgentInstanceId
  method: MoveMethod
  reason: MoveReason
  /** What was the matter with `from_instance`. */
  because?: OutReason
  /** The allowance that ran out: a usage window's id. */
  window?: string
  /** The model it goes on with, when that is another one. */
  model?: string
}

/** A native frame no item models, kept visible. */
export interface UnmodelledBody {
  type: "unmodelled"
  /** The frame's native type or method. */
  frame: string
  /** At most `UNMODELLED_PAYLOAD_CAP` bytes of JSON. */
  payload?: unknown
  truncated?: boolean
}

/** What the UI renders an item as: an unknown item renders as `unmodelled`. */
export function itemRenderKind(item: Item): Exclude<ItemType, "unknown"> {
  return item.type === "unknown" ? "unmodelled" : item.type
}

/**
 * An item with its open tags normalized: an unknown body keeps only the
 * common fields; `null` when `value` isn't an item.
 */
export function parseItem(value: unknown): Item | null {
  if (!isRecord(value) || typeof value.id !== "string") return null
  const item = value as unknown as Item
  if (oneOf(item.type, ITEM_TYPES, "unknown") === "unknown") {
    return {
      id: item.id,
      turn_id: item.turn_id,
      parent_id: item.parent_id,
      status: item.status,
      at: item.at,
      type: "unknown",
    }
  }
  switch (item.type) {
    case "user_message":
      return {
        ...item,
        source: oneOf(item.source, USER_MESSAGE_SOURCES, "unknown"),
      }
    case "tool_call":
      return normalizeToolCall(item)
    case "background_task":
      return {
        ...item,
        kind: oneOf(item.kind, BACKGROUND_TASK_KINDS, "other"),
      }
    case "notice":
      if (item.code === undefined) return item
      return { ...item, code: oneOf(item.code, NOTICE_CODES, "other") }
    case "error":
      return { ...item, failure: normalizeFailure(item.failure) }
    case "segment_boundary":
      if (item.because === undefined) return item
      return { ...item, because: oneOf(item.because, OUT_REASONS, "other") }
    default:
      return item
  }
}

type ToolCallItem = Extract<Item, { type: "tool_call" }>

function normalizeToolCall(item: ToolCallItem): ToolCallItem {
  const next: ToolCallItem = {
    ...item,
    canonical: oneOf(item.canonical, TOOL_CANONICALS, "other"),
  }
  if (item.kind !== undefined) {
    next.kind = oneOf(item.kind, TOOL_KINDS, "other")
  }
  const approval = item.approval
  if (approval && approval.origin !== undefined) {
    next.approval = { ...approval, origin: parseAnswerOrigin(approval.origin) }
  }
  return next
}
