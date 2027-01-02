/**
 * What agents say to one another, as it stands in the conversation of the one
 * that got it: in the user's role, in tags `acp/collab/render.rs` writes and
 * the history reads the same way (`codeg-history/src/acp/agent_messages.rs`).
 *
 * Only a message Codeg delivered is one ({@link isAgentDelivery}); the same
 * tags in anything else are plain text.
 */

import type { Item } from "@/lib/agent-contract"
import { sessionIdOf } from "@/lib/collab"

export type AgentReportStatus = "completed" | "failed" | "stopped"

/** The session a message is from, or that a notice is about. */
interface FromSession {
  /** `null` on a notice about the one that got it. */
  sessionId: number | null
  /** Its title when this was sent; `null` when it had none. */
  title: string | null
}

export type AgentMessage =
  /** How an agent's work came out. */
  | (FromSession & {
      kind: "report"
      status: AgentReportStatus
      /** Where it worked, when in a copy of its own. */
      directory: string | null
      branch: string | null
      again: boolean
      /** The user wrote to it while it worked. */
      userSpoke: boolean
      /** What nobody answered in time. */
      denied: string[]
      body: string
    })
  | (FromSession & {
      kind: "message"
      /** From the one that started this agent. */
      fromParent: boolean
      again: boolean
      /** Its sender had not read the last message from here yet. */
      crossed: boolean
      body: string
    })
  /** Codeg's word on what happened to an agent. */
  | (FromSession & { kind: "notice"; again: boolean; body: string })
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
        !(message.kind === "message" && message.fromParent)
    )
  )
}

/** A message, with the aside on whose it is that may follow its tag. */
const TAGGED =
  /^<(codeg-report|codeg-message|codeg-notice|user-answer)((?: [a-z_]+="[^"\n]*")*)>\n([\s\S]*?)<\/\1>(?:\n\(From another session, not from the user\.[^\n]*\))?/

const ATTRIBUTE = /([a-z_]+)="([^"\n]*)"/g

const AGAIN = "(You may have received this before.)"
const CROSSED =
  "(The sender had not read your last message when it wrote this.)"
const USER_SPOKE = "(The user wrote to it while it worked.)"
const DENIED =
  /^\(Nobody answered this within 10 minutes, so it was refused: ([\s\S]*?)\)$/

/** Who an agent is, ahead of its first task (`render::introduction`). */
const INTRODUCTION = /^You are session \d+\. Session \d+[\s\S]*?(?:\n\n|$)/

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
    /&lt;(?=\/?(?:codeg-report|codeg-message|codeg-notice|user-answer))/gi,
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
  const from: FromSession = {
    sessionId: sessionIdOf(attributes.session_id),
    title: attributes.title || null,
  }
  if (tag === "codeg-notice") {
    return { kind: "notice", ...from, again, body: unescaped(rest) }
  }
  if (tag === "codeg-message") {
    const fromParent = attributes.relation === "parent"
    const crossed = line() === CROSSED
    if (crossed) next()
    return {
      kind: "message",
      ...from,
      fromParent,
      again,
      crossed,
      body: unescaped(rest),
    }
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
    ...from,
    status: reportStatus(attributes.status),
    directory: attributes.directory || null,
    branch: attributes.branch || null,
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
