/**
 * What agents say to one another, as it stands in the conversation of the one
 * that got it: in the user's role, in tags `acp/collab/render.rs` writes and
 * the history reads the same way (`codeg-history/src/acp/agent_messages.rs`).
 *
 * Only a message Codeg delivered is one ({@link isAgentDelivery}); the same
 * tags in anything else are plain text.
 */

import type { Item } from "@/lib/agent-contract"
import { collabNameKey, COLLAB_PARENT } from "@/lib/collab"
import { coerceAgentType } from "@/lib/delegation-card"
import type { AgentType } from "@/lib/types"

export type AgentReportStatus = "completed" | "failed" | "stopped"

export type AgentMessage =
  /** How an agent's work came out. */
  | {
      kind: "report"
      from: string
      agentType: AgentType | null
      status: AgentReportStatus
      again: boolean
      /** The user wrote to it while it worked. */
      userSpoke: boolean
      /** What nobody approved in time. */
      denied: string[]
      body: string
    }
  | {
      kind: "message"
      from: string
      agentType: AgentType | null
      again: boolean
      body: string
    }
  /** Codeg's word on what happened to an agent. */
  | { kind: "notice"; from: string; again: boolean; body: string }
  /** The user's answer to a question asked here. */
  | { kind: "answer"; again: boolean; body: string }
  /** What the agent of this conversation was started for. */
  | { kind: "task"; body: string }

/** Whether an item in the user's role is one Codeg delivered for an agent. */
export function isAgentDelivery(item: Item): boolean {
  return item.type === "user_message" && item.source === "collab"
}

/**
 * Whether what was delivered is part of the reply it came in: what became of
 * the agents that reply set to work, and what they say. A task, and what the
 * one that started this agent says, set it to work themselves, as the user's
 * message does.
 */
export function joinsReply(messages: readonly AgentMessage[]): boolean {
  return (
    messages.length > 0 &&
    messages.every(
      (message) =>
        message.kind !== "task" &&
        !("from" in message && collabNameKey(message.from) === COLLAB_PARENT)
    )
  )
}

const TAGGED =
  /^<(agent-report|agent-message|agent-notice|user-answer)((?: [a-z_]+="[^"\n]*")*)>\n([\s\S]*?)<\/\1>/

const ATTRIBUTE = /([a-z_]+)="([^"\n]*)"/g

const AGAIN = "(You may have received this before.)"
const USER_SPOKE = "(The user wrote to it while it worked.)"
const DENIED =
  /^\(Nobody approved this in time, so it was refused: ([\s\S]*?)\)$/

/** Who an agent is, ahead of its first task (`render::introduction`). */
const INTRODUCTION =
  /^You are `[^`]+`, started by another agent[^\n]*(?:\n\n|$)/

function attributesOf(raw: string): Record<string, string> {
  const out: Record<string, string> = {}
  for (const [, name, value] of raw.matchAll(ATTRIBUTE)) {
    out[name!] = value!
      .replace(/&gt;/g, ">")
      .replace(/&lt;/g, "<")
      .replace(/&quot;/g, '"')
      .replace(/&amp;/g, "&")
  }
  return out
}

/** The words as they were before their tags were made plain text. */
function unescaped(text: string): string {
  return text.replace(
    /&lt;(?=\/?(?:agent-report|agent-message|agent-notice|user-answer))/gi,
    "<"
  )
}

function reportStatus(raw: string | undefined): AgentReportStatus {
  return raw === "failed" || raw === "stopped" ? raw : "completed"
}

function messageOf(
  tag: string,
  rawAttributes: string,
  inner: string
): AgentMessage {
  const attributes = attributesOf(rawAttributes)
  let rest = inner.trim()
  const line = (): string => rest.split("\n", 1)[0]!
  const next = () => {
    rest = rest.slice(line().length + 1)
  }
  let again = false
  if (line() === AGAIN) {
    again = true
    next()
  }
  if (tag === "user-answer") {
    return { kind: "answer", again, body: unescaped(rest) }
  }
  if (tag === "agent-notice") {
    const from = attributes.about ?? ""
    return { kind: "notice", from, again, body: unescaped(rest) }
  }
  const from = attributes.from ?? ""
  const agentType = coerceAgentType(attributes.agent_type)
  if (tag === "agent-message") {
    return { kind: "message", from, agentType, again, body: unescaped(rest) }
  }
  let userSpoke = false
  if (line() === USER_SPOKE) {
    userSpoke = true
    next()
  }
  const denied: string[] = []
  for (let match = DENIED.exec(line()); match; match = DENIED.exec(line())) {
    denied.push(unescaped(match[1]!))
    next()
  }
  return {
    kind: "report",
    from,
    agentType,
    status: reportStatus(attributes.status),
    again,
    userSpoke,
    denied,
    body: unescaped(rest),
  }
}

/** The messages a delivery's text holds, in their order. A task has no tags:
 *  it is all up to the next part that has. */
export function parseAgentMessages(text: string): AgentMessage[] {
  const out: AgentMessage[] = []
  let rest = text.trim().replace(INTRODUCTION, "").trim()
  while (rest) {
    const tagged = TAGGED.exec(rest)
    if (tagged) {
      out.push(messageOf(tagged[1]!, tagged[2]!, tagged[3]!))
      rest = rest.slice(tagged[0].length).trim()
      continue
    }
    let end = rest.length
    for (const gap of rest.matchAll(/\n\n</g)) {
      if (TAGGED.test(rest.slice(gap.index + 2))) {
        end = gap.index
        break
      }
    }
    out.push({ kind: "task", body: unescaped(rest.slice(0, end).trim()) })
    rest = rest.slice(end).trim()
  }
  return out
}
