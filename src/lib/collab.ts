import type { AgentType } from "@/lib/types"

// ─── What agents that start agents look like from outside ──────────────────
// Mirrors `acp/collab/view.rs`, snake_case like it.

/** Something in a tree changed: whoever shows it reads it again. */
export const COLLAB_CHANGED_EVENT = "collab://changed"

export interface CollabChanged {
  root_id: number
}

export type CollabAgentStatus =
  | "running"
  | "waiting_for_user"
  | "waiting_for_limit"
  | "waiting_for_agents"
  | "completed"
  | "failed"
  | "stopped"

export type CollabRunState =
  | "starting"
  | "running"
  | "waiting_for_agents"
  | "completed"
  | "failed"
  | "stopped"

export type CollabStoppedBy = "user" | "parent" | "settled"

/** An agent another one started: a conversation of its own, with a name. */
export interface CollabAgent {
  conversation_id: number
  parent_id: number
  name: string
  agent_type: AgentType
  /** The owner's assistant it runs as (its `uid`). */
  bot_uid: string | null
  /** What it is for in a few words, where that was given. */
  title: string | null
  task: string
  /** What the user picked for it, as `model=…&effort=…`. */
  options: string | null
  status: CollabAgentStatus
  /** Since when it stands like that. */
  since: string
  deleted: boolean
  /** Its last run. */
  run_id: string | null
  /** The connection it is open on. */
  connection_id: string | null
}

/** One thing an agent was asked to do, up to its report. */
export interface CollabRun {
  id: string
  conversation_id: number
  state: CollabRunState
  request: string
  /** The tool calls its turns so far have finished. */
  steps: number
  reply: string | null
  error: string | null
  stopped_by: CollabStoppedBy | null
  /** What nobody approved in time. */
  denied: string[]
  created_at: string
  ended_at: string | null
}

export type CollabMessageKind =
  | "task"
  | "message"
  | "report"
  | "notice"
  | "answer"

export interface CollabMessage {
  id: number
  /** `null`: Codeg itself, or the user. */
  from_id: number | null
  to_id: number
  kind: CollabMessageKind
  /** On a report: the run it is of. On a task or a message: the run it began
   *  or joined, once delivered. */
  run_id: string | null
  state: "pending" | "sending" | "delivered" | "dropped"
  dropped: "not_delivered" | "unknown" | null
  channel: "turn" | "steer" | "pull" | "tool_result" | null
  delivery_id: string | null
}

export interface CollabTree {
  root_id: number
  /** The user stopped the root, and its agents' reports wait. */
  root_paused: boolean
  agents: CollabAgent[]
  /** Oldest first. */
  runs: CollabRun[]
  /** Oldest first. */
  messages: CollabMessage[]
}

/** The conversations with work left with their agents, and those with a
 *  question the user hasn't answered. */
export interface CollabAtWork {
  roots: number[]
  asking: number[]
}

/** The one that started an agent, as that agent calls it. */
export const COLLAB_PARENT = "parent"

type Tree = CollabTree | null | undefined

/** What two names that count as the same come to (`acp/collab/names.rs`). */
export function collabNameKey(name: string): string {
  return name.trim().normalize("NFKC").toLowerCase()
}

export function collabRun(
  tree: Tree,
  runId: string | null | undefined
): CollabRun | null {
  if (!tree || !runId) return null
  return tree.runs.find((run) => run.id === runId) ?? null
}

export function collabMessage(
  tree: Tree,
  messageId: number | null | undefined
): CollabMessage | null {
  if (!tree || messageId == null) return null
  return tree.messages.find((message) => message.id === messageId) ?? null
}

export function collabAgent(
  tree: Tree,
  conversationId: number | null | undefined
): CollabAgent | null {
  if (!tree || conversationId == null) return null
  return (
    tree.agents.find((agent) => agent.conversation_id === conversationId) ??
    null
  )
}

/** The agent called `name`. A name is free again once its agent is deleted, so
 *  the one that is there comes first, and the latest of those deleted next. */
export function collabAgentNamed(
  tree: Tree,
  name: string | null | undefined
): CollabAgent | null {
  if (!tree || !name) return null
  const key = collabNameKey(name)
  const called = tree.agents.filter(
    (agent) => collabNameKey(agent.name) === key
  )
  return (
    called.find((agent) => !agent.deleted) ?? called[called.length - 1] ?? null
  )
}

/** The agents `conversationId` started, those deleted left out. */
export function collabAgentsOf(
  tree: Pick<CollabTree, "agents"> | null | undefined,
  conversationId: number
): CollabAgent[] {
  if (!tree) return []
  return tree.agents.filter(
    (agent) => agent.parent_id === conversationId && !agent.deleted
  )
}

/** Whether an agent has work left, whatever holds it up. */
export function collabAgentIsAtWork(agent: CollabAgent): boolean {
  return (
    agent.status !== "completed" &&
    agent.status !== "failed" &&
    agent.status !== "stopped"
  )
}
