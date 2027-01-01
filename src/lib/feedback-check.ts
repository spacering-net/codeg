/**
 * Parsing helper for the codeg-mcp `check_user_feedback` tool result, shared by
 * the timeline's feedback-check row and the adapter pass that hides no-op
 * checks (`dropHiddenFeedbackChecks`).
 *
 * The tool polls for live-steering notes the user sent mid-turn. Its result is
 * persisted differently per host:
 *   - Codex wraps it in an exec-style envelope:
 *       "Wall time: 0.0029 seconds\nOutput:\n{json}"
 *   - Other CLIs may persist the bare structured JSON, the full MCP result
 *     ({ content, structuredContent }), or just the human-readable text.
 *
 * The structured shape is:
 *   { "count": 1, "feedback": [{ "created_at": "…ISO…", "text": "…" }] }
 * `count: 0` / `feedback: []` means "no new feedback". We key visibility off the
 * `feedback` array (the texts to show), not `count`, so a truncated transcript
 * that kept only the count still resolves to "nothing to render".
 *
 * What other agents wrote comes in a part of its own,
 *   { "agent_messages": { "delivery_id": "cd-…", "text": "<agent-report …" } }
 * or, in the text, behind a line that says so. It is not the user's.
 */

import { parseAgentMessages, type AgentMessage } from "@/lib/agent-messages"

export interface FeedbackEntry {
  /** ISO 8601 send time, or null when only the human-readable text survived. */
  createdAt: string | null
  text: string
}

export interface FeedbackCheckOutcome {
  /** The received notes. Empty means the check found no new feedback. */
  entries: FeedbackEntry[]
  /** What other agents sent meanwhile, which comes with the same check. */
  fromAgents?: { deliveryId: string | null; messages: AgentMessage[] }
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

/** Codex's record of a call: a header, then what came back. */
const EXEC_HEADER = /^Wall time:[\s\S]*?\nOutput:\n/

/**
 * The JSON a result is, when all of it is. A report inside a result in words
 * may well hold JSON of its own, which says nothing of the check. Codex's
 * record may end in a stray cursor character.
 */
function parseWhole(text: string): unknown {
  if (!/^[{[]/.test(text)) return null
  try {
    return JSON.parse(text.replace(/([}\]])[^}\]]?$/, "$1"))
  } catch {
    return null
  }
}

function parseEntries(raw: unknown): FeedbackEntry[] {
  if (!Array.isArray(raw)) return []
  const out: FeedbackEntry[] = []
  for (const item of raw) {
    const obj = asRecord(item)
    if (!obj) continue
    const text = typeof obj.text === "string" ? obj.text : ""
    // A note with no text carries nothing to display; drop it.
    if (!text.trim()) continue
    const createdAt =
      typeof obj.created_at === "string"
        ? obj.created_at
        : typeof obj.createdAt === "string"
          ? obj.createdAt
          : null
    out.push({ createdAt, text })
  }
  return out
}

/** What the companion puts ahead of the words of other agents: a paragraph of
 *  its own, their tags right behind it. */
const FROM_AGENTS =
  /(?:^|\n\n)Messages from other agents, not from the user[^\n]*:\n\n(?=<)/

function fromAgentsOf(
  text: string,
  deliveryId: string | null
): FeedbackCheckOutcome["fromAgents"] {
  const messages = parseAgentMessages(text)
  return messages.length > 0 ? { deliveryId, messages } : undefined
}

const NUMBERED_LINE_RE = /^\s*\d+\.\s+(.+?)\s*$/gm

/**
 * Reconstruct the feedback-check outcome from the persisted tool result.
 *
 * Returns `null` when there is no result yet (the call is still in flight) or
 * the text is unrecognizable — callers treat that the same as "no feedback to
 * show". A successful parse with `entries: []` is the explicit "no new feedback"
 * case, distinct from `null` only in that we know the check actually ran.
 */
export function parseFeedbackCheckOutcome(
  output: string | null | undefined
): FeedbackCheckOutcome | null {
  if (!output || !output.trim()) return null

  const text = output.trim().replace(EXEC_HEADER, "").trim()

  // Primary: the structured `{ count, feedback }` envelope, possibly nested
  // under `structuredContent` (full MCP result).
  const whole = parseWhole(text)
  const obj = asRecord(whole)
  const env =
    obj && (Array.isArray(obj.feedback) || typeof obj.count === "number")
      ? obj
      : asRecord(obj?.structuredContent)
  if (env) {
    const agents = asRecord(env.agent_messages)
    const fromAgents =
      typeof agents?.text === "string"
        ? fromAgentsOf(
            agents.text,
            typeof agents.delivery_id === "string" ? agents.delivery_id : null
          )
        : undefined
    if (Array.isArray(env.feedback)) {
      return { entries: parseEntries(env.feedback), fromAgents }
    }
    // Count present without the array (truncated payload): nothing to show.
    if (typeof env.count === "number") return { entries: [], fromAgents }
  }
  // An MCP result, or its content alone, that kept only the words.
  const content = Array.isArray(whole) ? whole : obj?.content
  const words = Array.isArray(content) ? asRecord(content[0])?.text : null
  if (typeof words === "string") return parseFeedbackCheckOutcome(words)

  // Fallback: the companion's human-readable text, for any CLI that keeps
  // `content` instead of `structuredContent`.
  //   "No new feedback from the user. Continue with your current plan."
  //   "N message(s) arrived while you were working … \n1. <text>\n2. <text>\n"
  //   (older companions: "The user sent N message(s) … ")
  //   "Messages from other agents, not from the user (…):\n\n<agent-report …"
  const line = FROM_AGENTS.exec(text)
  const own = line ? text.slice(0, line.index) : text
  const fromAgents = line
    ? fromAgentsOf(text.slice(line.index + line[0].length), null)
    : undefined
  if (
    /the user sent\b|message\(s\) arrived while you were working/i.test(own)
  ) {
    const entries = [...own.matchAll(NUMBERED_LINE_RE)].map((m) => ({
      createdAt: null,
      text: m[1],
    }))
    if (entries.length > 0) return { entries, fromAgents }
  }
  if (fromAgents || /no new feedback/i.test(own)) {
    return { entries: [], fromAgents }
  }
  return null
}

/**
 * Whether a `check_user_feedback` result should surface a capsule at all. True
 * only when the check actually received something — the no-feedback / in-flight /
 * unparseable cases stay hidden so routine polls don't clutter the transcript.
 */
export function feedbackCheckHasContent(
  output: string | null | undefined
): boolean {
  const outcome = parseFeedbackCheckOutcome(output)
  return !!outcome && (outcome.entries.length > 0 || !!outcome.fromAgents)
}
