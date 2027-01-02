/**
 * The calls of the tools agents have for one another (`start_agent`,
 * `tell_agent`, `list_agents`, `stop_agent`), as their rows read them: what was
 * asked, and what came back (`acp/collab/tools.rs`).
 *
 * An answer is JSON with what is certain when the call returns, a list plain
 * text; how the agent goes on is in the tree (`collab.ts`), found by the session
 * or the message the answer names. A refusal is a sentence.
 */

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { findArgs } from "@/lib/codeg-mcp-tool"
import {
  collabAgent,
  collabMessage,
  collabRun,
  sessionIdOf,
  type CollabAgent,
  type CollabMessage,
  type CollabRun,
  type CollabTree,
} from "@/lib/collab"
import { coerceAgentType } from "@/lib/delegation-card"
import { extractEmbeddedJsonObject } from "@/lib/embedded-json"
import { isUnsettledToolCall } from "@/lib/tool-call-lifecycle"
import {
  isAgentTool,
  normalizeToolName,
  toolCallFamily,
  type AgentTool,
} from "@/lib/tool-call-normalization"
import type { AgentType } from "@/lib/types"

/** One session, as `list_agents` showed it. */
export interface ListedSession {
  id: number
  title: string | null
  /** The kind of agent, as the list has it. */
  agent: string
  /** How it stood then, in the list's words. */
  status: string
  /** What the list says of it besides. */
  notes: string[]
}

/** What the sessions of a list are to the one that asked for it. */
export type ListedGroupKind = "parent" | "siblings" | "own" | "others"

export interface ListedGroup {
  kind: ListedGroupKind
  sessions: ListedSession[]
}

export interface AgentToolCall {
  tool: AgentTool
  /** The session it started, or is for. */
  sessionId: number | null
  /** What `start_agent` was asked for: a kind, or a source of one. */
  agentType: AgentType | null
  /** What `start_agent` said it is for, in a few words. */
  title: string | null
  task: string | null
  message: string | null
  messageId: number | null
  /** What it answered, in words. */
  answer: string | null
  /** `list_agents` only; `null` when its answer can't be read. */
  listed: ListedGroup[] | null
  /** Refused, gone wrong or cancelled, whether or not it says why. */
  failed: boolean
  /** Why it was refused, or what went wrong. */
  error: string | null
}

type Fields = Record<string, unknown>

const record = (value: unknown): Fields | null =>
  value && typeof value === "object" && !Array.isArray(value)
    ? (value as Fields)
    : null

const text = (from: Fields | null, key: string): string | null => {
  const value = from?.[key]
  return typeof value === "string" && value.trim() ? value.trim() : null
}

/** Which of these tools a call is, `null` for any other: known by the family
 *  the backend gave the call, never by a name another agent's own tool may
 *  have. */
export function agentToolOf(
  part: Pick<AdaptedToolCallPart, "toolName" | "canonical">
): AgentTool | null {
  if (toolCallFamily(part) !== "codeg") return null
  const name = normalizeToolName(part.toolName)
  return isAgentTool(name) ? name : null
}

const hasArguments: Record<AgentTool, (args: Fields) => boolean> = {
  start_agent: (args) => "task" in args || "agent_type" in args,
  tell_agent: (args) => "message" in args,
  stop_agent: (args) => "session_id" in args,
  list_agents: () => false,
}

const isAnswer = (value: Fields): boolean =>
  sessionIdOf(value.session_id) !== null && typeof value.message === "string"

/** The first line of a list. */
const LIST_START = /^You are session \d+/m

/** A host's envelope around an MCP result around its text is six deep. */
const MAX_DEPTH = 8

/** The answer in a result, whatever the host wrapped it in; or its words. */
function readAnswer(
  value: unknown,
  depth = 0
): { answer: Fields | null; words: string | null } {
  const none = { answer: null, words: null }
  if (depth > MAX_DEPTH || value === null || value === undefined) return none
  if (typeof value === "string") {
    const words = value.trim()
    if (!words) return none
    // JSON in it is part of what it says of somebody.
    if (LIST_START.test(words)) return { answer: null, words }
    let parsed: unknown
    try {
      parsed = JSON.parse(words)
    } catch {
      parsed = extractEmbeddedJsonObject(words)
    }
    const inner = parsed ? readAnswer(parsed, depth + 1) : none
    return inner.answer || inner.words ? inner : { answer: null, words }
  }
  if (Array.isArray(value)) return readAnswer(value[0], depth + 1)
  const fields = record(value)
  if (!fields) return none
  if (isAnswer(fields)) return { answer: fields, words: null }
  for (const key of ["structuredContent", "result", "Ok", "ok", "content"]) {
    if (fields[key] === undefined || fields[key] === null) continue
    const inner = readAnswer(fields[key], depth + 1)
    if (inner.answer || inner.words) return inner
  }
  for (const key of ["text", "error"]) {
    if (typeof fields[key] === "string")
      return readAnswer(fields[key], depth + 1)
  }
  return none
}

const LISTED_GROUPS: Readonly<Record<string, ListedGroupKind>> = {
  "Started you:": "parent",
  "Started by the same session:": "siblings",
  "Agents you started:": "own",
  "Other sessions at work:": "others",
}

/** What may stand in a list besides its groups. */
const LIST_REMARK = /^(?:Nobody else is at work\.|\d+ more ended earlier\b.*)$/

/** The groups of a list, as `acp/collab/tools.rs` writes it; `null` for words
 *  that hold anything else. */
function listedGroups(words: string | null): ListedGroup[] | null {
  const start = words?.search(LIST_START) ?? -1
  if (!words || start < 0) return null
  const groups: ListedGroup[] = []
  for (const line of words.slice(start).split("\n").slice(1)) {
    const row = line.trim()
    if (!row || LIST_REMARK.test(row)) continue
    const kind = LISTED_GROUPS[row]
    if (kind) {
      groups.push({ kind, sessions: [] })
      continue
    }
    const sessions = groups[groups.length - 1]?.sessions
    if (!sessions) return null
    if (line.startsWith("      ")) {
      if (sessions.length === 0) return null
      sessions[sessions.length - 1].notes.push(row)
      continue
    }
    const parts = row.split(" · ")
    const id = sessionIdOf(parts[0])
    if (id === null || parts.length !== 4) return null
    const [, called, agent, status] = parts
    const title = called === "untitled" ? null : called
    sessions.push({ id, title, agent, status, notes: [] })
  }
  return groups
}

/** `codex` of `codex@work`: the kind a source is of. */
function kindOf(target: string | null): AgentType | null {
  return target ? coerceAgentType(target.split("@", 1)[0]) : null
}

function parse(part: AdaptedToolCallPart, tool: AgentTool): AgentToolCall {
  const args = part.input ? findArgs(part.input, hasArguments[tool]) : null
  const marked = part.state === "output-error" || !!part.errorText?.trim()
  const { answer, words } = readAnswer(
    part.errorText?.trim() ? part.errorText : part.output
  )
  const lists = tool === "list_agents"
  // Some hosts drop the mark that a result is an error: words where an answer
  // belongs are a refusal all the same.
  const refused = marked || (!lists && !answer && !isUnsettledToolCall(part))
  const error = refused ? words : null
  const messageId = answer?.message_id
  return {
    tool,
    // Only the answer knows which one was started.
    sessionId: sessionIdOf(
      tool === "start_agent"
        ? answer?.session_id
        : (answer?.session_id ?? args?.session_id)
    ),
    agentType: kindOf(text(args, "agent_type")),
    title: text(args, "title"),
    task: text(args, "task"),
    message: text(args, "message"),
    messageId: typeof messageId === "number" ? messageId : null,
    answer: lists && !marked ? words : text(answer, "message"),
    listed: lists && !marked ? listedGroups(words) : null,
    failed: marked || error !== null,
    error,
  }
}

const cache = new WeakMap<AdaptedToolCallPart, AgentToolCall | null>()

/** The call, parsed once for each part; `null` when it is none of these. */
export function agentToolCall(part: AdaptedToolCallPart): AgentToolCall | null {
  const cached = cache.get(part)
  if (cached !== undefined) return cached
  const tool = agentToolOf(part)
  const call = tool ? parse(part, tool) : null
  cache.set(part, call)
  return call
}

/** Whether `sessionId` started `conversationId`: its work isn't this one's to
 *  show. */
const isParentOf = (
  tree: CollabTree,
  sessionId: number | null,
  conversationId: number
): boolean =>
  sessionId !== null &&
  collabAgent(tree, conversationId)?.parent_id === sessionId

/** The agent a call of `conversationId` is about; `null` for one that is not
 *  in its tree, and for one it starts till the call says which that is: two may
 *  be started for the same at once. */
export function agentOfCall(
  tree: CollabTree | null,
  conversationId: number | null,
  call: AgentToolCall
): CollabAgent | null {
  if (!tree || conversationId === null) return null
  return collabAgent(tree, call.sessionId)
}

/** The run a `start_agent` or `tell_agent` call of `conversationId` set going,
 *  or put a word into; `null` for a word to the one that started it. */
export function runOfCall(
  tree: CollabTree | null,
  conversationId: number | null,
  call: AgentToolCall
): CollabRun | null {
  const agent = agentOfCall(tree, conversationId, call)
  if (!tree || conversationId === null || !agent) return null
  if (call.tool === "tell_agent") {
    if (isParentOf(tree, call.sessionId, conversationId)) return null
    return collabRun(tree, collabMessage(tree, call.messageId)?.run_id)
  }
  return (
    tree.runs.find((run) => run.conversation_id === agent.conversation_id) ??
    null
  )
}

/**
 * The message of `conversationId` whose row is where what the agent waits for
 * is answered: the one that had the last word in what it works at now, or what
 * it was started with, when another agent or itself set it on this.
 */
export function speakingMessage(
  tree: CollabTree | null,
  conversationId: number | null,
  agent: CollabAgent | null
): CollabMessage | null {
  if (!tree || conversationId === null || !agent?.run_id) return null
  if (isParentOf(tree, agent.conversation_id, conversationId)) return null
  let started: CollabMessage | null = null
  let last: CollabMessage | null = null
  for (const message of tree.messages) {
    if (
      message.from_id !== conversationId ||
      message.to_id !== agent.conversation_id
    ) {
      continue
    }
    if (message.kind === "task") started = message
    else if (message.kind !== "message") continue
    if (message.run_id === agent.run_id) last = message
  }
  return last ?? started
}
