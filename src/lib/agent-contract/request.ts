import type { QuestionSpec } from "@/lib/types"

import { isRecord, oneOf } from "./guards"
import type { ItemId, RequestId, TurnId } from "./ids"

/**
 * One open request (Rust `Request`, renamed here so it doesn't shadow the DOM
 * `Request`): who it belongs to, how it can be answered, and what it asks.
 */
export type AgentRequest = RequestCommon & RequestPayload

interface RequestCommon {
  request_id: RequestId
  /** Absent for a request outside any turn (a workspace-trust card). */
  turn_id?: TurnId
  /** The item it concerns (the tool call of an approval). */
  item_id?: ItemId
  response_route: ResponseRoute
  /** It survives its turn's end and doesn't hold turn end. */
  outlives_turn?: boolean
}

/** How an answer reaches the agent. */
export type ResponseRoute = "live" | "message" | "not_resumable"

/** Open: an unknown `type` reads as `"unknown"` (which can be declined). */
export const REQUEST_TYPES = [
  "approval",
  "question",
  "form",
  "url",
  "unknown",
] as const satisfies readonly RequestPayload["type"][]

export type RequestPayload =
  | ApprovalPayload
  | { type: "question"; questions: QuestionSpec[] }
  | FormPayload
  | { type: "url"; server?: string; message: string; url: string }
  | { type: "unknown" }

/** Choose one of the agent's own options; told apart by `subject`. */
export interface ApprovalPayload {
  type: "approval"
  subject: ApprovalSubject
  title: string
  /** Markdown body: a plan, what a folder would run, an explanation. */
  detail?: string
  path?: string
  /** What the card lists: hooks, MCP servers, imported files. */
  entries?: string[]
  options: ApprovalOption[]
}

/** Open: an unknown subject reads as `"unknown"`. */
export const APPROVAL_SUBJECTS = [
  "tool",
  "plan",
  "workspace_trust",
  "hooks",
  "mcp_servers",
  "external_imports",
  "unknown",
] as const
export type ApprovalSubject = (typeof APPROVAL_SUBJECTS)[number]

/** One option of an approval: the agent's own, unchanged. */
export interface ApprovalOption {
  /** The native option id. */
  option_id: string
  label: string
  description?: string
  /** For display and ranking only, never to pick a decision. */
  intent?: OptionIntent
  /** The mode a plan approval's option continues in. */
  target_mode?: string
  /** The value its label names (a command prefix, a host, a mode), for saying
   *  the label in another language. */
  subject?: string
}

export interface OptionIntent {
  action: "allow" | "reject"
  scope: "once" | "turn" | "session" | "always"
}

export interface FormPayload {
  type: "form"
  /** The MCP server asking, when it is one. */
  server?: string
  message: string
  fields: FormField[]
}

export type FormField = FormFieldCommon & FormFieldKind

interface FormFieldCommon {
  /** The key its value is answered under. */
  key: string
  title?: string
  description?: string
  required?: boolean
}

export type FormFieldKind =
  | {
      type: "text"
      /** `email`, `uri`, `date` or `date-time`. */
      format?: string
      min_length?: number
      max_length?: number
      default?: string
    }
  | {
      type: "number"
      integer?: boolean
      minimum?: number
      maximum?: number
      default?: number
    }
  | { type: "boolean"; default?: boolean }
  | { type: "choice"; choices: FormChoice[]; default?: string }
  | {
      type: "choices"
      choices: FormChoice[]
      min_items?: number
      max_items?: number
      default?: string[]
    }

export interface FormChoice {
  value: string
  title?: string
}

/** An answer to a request. Every card can be declined. */
export type RequestAnswer =
  | { type: "option"; option_id: string; feedback?: string }
  | { type: "answers"; answers: QuestionReply[] }
  | { type: "form"; values: Record<string, unknown> }
  | { type: "accept" }
  | { type: "decline"; feedback?: string }

/** One answered question: the chosen labels, or the typed "Other" text. */
export interface QuestionReply {
  question_id: string
  labels: string[]
}

/** Why a request went away unanswered. Open: unknown reads as `"other"`. */
export const CANCEL_CAUSES = [
  "turn_ended",
  "agent_withdrew",
  "timed_out",
  "session_ended",
  "moved",
  "other",
] as const
export type CancelCause = (typeof CANCEL_CAUSES)[number]

/** Who answered. Open: an unknown `type` reads as `"other"`. */
export type AnswerOrigin =
  | { type: "user" }
  | { type: "chat_channel" }
  | { type: "cli_policy"; run_id: string }
  | { type: "assistant"; bot_id: number }
  | { type: "assistant_page" }
  | { type: "extension"; instance: string }
  /** Nobody: refused this once after it waited in vain, for an agent another
   *  agent started. */
  | { type: "unattended" }
  /** Codeg, for an agent another agent started: the user lets the one that
   *  started it do everything. */
  | { type: "parent" }
  /** The agent's own reviewer, in place of the user (Codex's auto-review). */
  | { type: "auto_review" }
  | { type: "other" }

export const ANSWER_ORIGIN_TYPES = [
  "user",
  "chat_channel",
  "cli_policy",
  "assistant",
  "assistant_page",
  "extension",
  "unattended",
  "parent",
  "auto_review",
  "other",
] as const satisfies readonly AnswerOrigin["type"][]

/** The compare-and-swap result of answering: only the first answer wins. */
export type RespondOutcome = "applied" | "already_resolved" | "gone"

export function parseCancelCause(value: unknown): CancelCause {
  return oneOf(value, CANCEL_CAUSES, "other")
}

export function parseAnswerOrigin(value: unknown): AnswerOrigin {
  if (!isRecord(value)) return { type: "other" }
  return oneOf(value.type, ANSWER_ORIGIN_TYPES, "other") === "other"
    ? { type: "other" }
    : (value as unknown as AnswerOrigin)
}

/**
 * A request with its open tags normalized: an unknown payload keeps only the
 * common fields; `null` when `value` isn't a request.
 */
export function parseRequest(value: unknown): AgentRequest | null {
  if (!isRecord(value) || typeof value.request_id !== "string") return null
  const request = value as unknown as AgentRequest
  if (oneOf(request.type, REQUEST_TYPES, "unknown") === "unknown") {
    return {
      request_id: request.request_id,
      turn_id: request.turn_id,
      item_id: request.item_id,
      response_route: request.response_route,
      outlives_turn: request.outlives_turn,
      type: "unknown",
    }
  }
  if (request.type !== "approval") return request
  return {
    ...request,
    subject: oneOf(request.subject, APPROVAL_SUBJECTS, "unknown"),
  }
}
