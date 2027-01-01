/**
 * The calls of the tools agents have for one another (`start_agent`,
 * `tell_agent`, `list_agents`, `stop_agent`), as their rows read them: what was
 * asked, and what came back (`acp/collab/tools.rs`).
 *
 * An answer is JSON with what is certain when the call returns; how the agent
 * goes on is in the tree (`collab.ts`), found by the run or the message the
 * answer names. A refusal is a sentence.
 */

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import { findArgs } from "@/lib/codeg-mcp-tool"
import {
  collabAgent,
  collabAgentNamed,
  collabMessage,
  collabNameKey,
  collabRun,
  COLLAB_PARENT,
  type CollabAgent,
  type CollabAgentStatus,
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

/** One agent, as `list_agents` gave it. */
export interface ListedAgent {
  name: string
  agentType: AgentType | null
  /** `idle`: a `parent` that does nothing. */
  status: CollabAgentStatus | "idle" | null
  statusFor: string | null
  /** What it is for: its title, or its task where it has none. */
  title: string | null
}

export interface AgentToolCall {
  tool: AgentTool
  name: string | null
  /** What `start_agent` was asked for: a kind, or a source of one. */
  agentType: AgentType | null
  /** What `start_agent` said it is for, in a few words. */
  title: string | null
  task: string | null
  message: string | null
  runId: string | null
  messageId: number | null
  /** The answer's own word: `started`, `delivered`, `stopped`, … */
  status: string | null
  /** `list_agents` only; `null` until it answered. */
  agents: ListedAgent[] | null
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
  // An envelope around the arguments may have a `name` too, the tool's.
  stop_agent: (args) =>
    typeof args.name === "string" && !args.name.endsWith("stop_agent"),
  list_agents: () => false,
}

const isAnswer = (value: Fields): boolean =>
  "run_id" in value ||
  "message_id" in value ||
  Array.isArray(value.agents) ||
  (typeof value.name === "string" && typeof value.status === "string")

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

const LISTED_STATUSES: ReadonlySet<string> = new Set([
  "running",
  "waiting_for_user",
  "waiting_for_limit",
  "waiting_for_agents",
  "completed",
  "failed",
  "stopped",
  "idle",
])

function listedAgents(answer: Fields | null): ListedAgent[] | null {
  if (!Array.isArray(answer?.agents)) return null
  return answer.agents.flatMap((entry) => {
    const agent = record(entry)
    const name = text(agent, "name")
    if (!name) return []
    const status = text(agent, "status")
    return [
      {
        name,
        agentType: coerceAgentType(agent?.agent_type),
        status:
          status && LISTED_STATUSES.has(status)
            ? (status as ListedAgent["status"])
            : null,
        statusFor: text(agent, "status_for"),
        title: text(agent, "title") ?? text(agent, "task"),
      },
    ]
  })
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
  // Some hosts drop the mark that a result is an error: words where an answer
  // belongs are a refusal all the same.
  const error = marked || (!answer && !isUnsettledToolCall(part)) ? words : null
  const messageId = answer?.message_id
  return {
    tool,
    name: text(answer, "name") ?? text(args, "name"),
    agentType: kindOf(text(args, "agent_type")),
    title: text(args, "title"),
    task: text(args, "task"),
    message: text(args, "message"),
    runId: text(answer, "run_id"),
    messageId: typeof messageId === "number" ? messageId : null,
    status: text(answer, "status"),
    agents: listedAgents(answer),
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

/** How much of a text a tree holds at least (`view::TEXT_CAP`, in bytes, a
 *  character taking up to four). */
const HELD_CHARS = 1000

const sameTask = (agent: CollabAgent, task: string | null): boolean =>
  task !== null &&
  agent.task.trim().slice(0, HELD_CHARS) === task.slice(0, HELD_CHARS)

/** The run a `start_agent` or `tell_agent` call of `conversationId` set going,
 *  or put a word into; `null` for a word to `parent`, whose work isn't this
 *  one's to show. */
export function runOfCall(
  tree: CollabTree | null,
  conversationId: number | null,
  call: AgentToolCall
): CollabRun | null {
  if (!tree || conversationId === null) return null
  if (call.tool === "tell_agent") {
    if (!agentOfCall(tree, conversationId, call)) return null
    return collabRun(tree, collabMessage(tree, call.messageId)?.run_id)
  }
  if (call.runId) return collabRun(tree, call.runId)
  // Before it answered, or without its answer: the agent it named, if that is
  // the one it asked for and not another of the name.
  const agent = agentOfCall(tree, conversationId, call)
  if (!agent) return null
  return (
    tree.runs.find((run) => run.conversation_id === agent.conversation_id) ??
    null
  )
}

/** The agent a call of `conversationId` is about; `null` for the one that
 *  started this one. */
export function agentOfCall(
  tree: CollabTree | null,
  conversationId: number | null,
  call: AgentToolCall
): CollabAgent | null {
  if (!tree || conversationId === null) return null
  if (call.tool === "start_agent") {
    const run = collabRun(tree, call.runId)
    if (run) return collabAgent(tree, run.conversation_id)
    // A refusal is not about whoever has the name, and an answer that names
    // its run is about no other.
    if (!call.name || call.runId || call.failed) return null
    const key = collabNameKey(call.name)
    return (
      tree.agents.find(
        (agent) =>
          agent.parent_id === conversationId &&
          collabNameKey(agent.name) === key &&
          sameTask(agent, call.task)
      ) ?? null
    )
  }
  if (!call.name || collabNameKey(call.name) === COLLAB_PARENT) return null
  if (call.messageId !== null) {
    return collabAgent(tree, collabMessage(tree, call.messageId)?.to_id)
  }
  if (call.failed) return null
  return collabAgentNamed(tree, call.name)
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
