import { type Failure, normalizeFailure } from "./failure"
import { isRecord, oneOf } from "./guards"
import type { ItemId, RequestId, TurnId } from "./ids"
import { type Item, type ItemStatus, parseItem } from "./item"
import {
  type AgentRequest,
  type AnswerOrigin,
  type CancelCause,
  type RequestAnswer,
  parseAnswerOrigin,
  parseCancelCause,
  parseRequest,
} from "./request"
import { type SessionPatch, parseSessionPatch } from "./session"

/**
 * One event on the wire: the connection's sequence number and the event,
 * side by side. Clients de-duplicate by `seq`.
 */
export type EventEnvelope = EventEnvelopeHeader & AgentEvent

interface EventEnvelopeHeader {
  seq: number
  connection_id: string
}

/**
 * What happened in a session. Open: an unknown `type` reads as `"unknown"`,
 * which every consumer ignores.
 * - `item.append_text`: `from` is the channel's length in UTF-8 bytes before
 *   the append; a copy of another length waits for the next upsert.
 * - `item.close` with `retracted` removes the item and its dependents.
 * - `item.rebind`: every reference to `from` moves to `to`.
 * - `turn.completed`: exactly one per `(turn_id, attempt)`.
 */
export type AgentEvent =
  | { type: "item.upsert"; item: Item }
  | {
      type: "item.append_text"
      item_id: ItemId
      channel: TextChannel
      from: number
      text: string
    }
  | {
      type: "item.append_output"
      item_id: ItemId
      text: string
      replace?: boolean
    }
  | { type: "item.close"; item_id: ItemId; status: ItemStatus }
  | { type: "item.rebind"; from: ItemId; to: ItemId }
  | {
      type: "turn.started"
      turn_id: TurnId
      attempt: number
      origin?: TurnOrigin
    }
  | {
      type: "turn.completed"
      turn_id: TurnId
      attempt: number
      origin?: TurnOrigin
      stop_reason: StopReason
      failure?: Failure
    }
  | { type: "session.patch"; patch: SessionPatch }
  | { type: "thread.reset" }
  | { type: "thread.truncate"; item_id: ItemId }
  | { type: "request.open"; request: AgentRequest }
  | {
      type: "request.resolved"
      request_id: RequestId
      answer: RequestAnswer
      origin?: AnswerOrigin
    }
  | { type: "request.withdrawn"; request_id: RequestId; cause: CancelCause }
  | { type: "unknown" }

export type AgentEventType = AgentEvent["type"]

export const AGENT_EVENT_TYPES = [
  "item.upsert",
  "item.append_text",
  "item.append_output",
  "item.close",
  "item.rebind",
  "turn.started",
  "turn.completed",
  "session.patch",
  "thread.reset",
  "thread.truncate",
  "request.open",
  "request.resolved",
  "request.withdrawn",
  "unknown",
] as const satisfies readonly AgentEventType[]

/** `text`: an item's text; `input`: a tool call's `input_streaming`. */
export type TextChannel = "text" | "input"

/** Who started a turn; absent means `prompt`. */
export type TurnOrigin = "prompt" | "agent"

/** Why a turn stopped. Open: unknown reads as `"other"`. */
export const STOP_REASONS = [
  "end_turn",
  "cancelled",
  "max_tokens",
  "max_turn_requests",
  "refusal",
  "error",
  "superseded",
  "other",
] as const
export type StopReason = (typeof STOP_REASONS)[number]

/**
 * An event with its open tags normalized, down to the item, request and
 * failure it carries; `null` when `value` isn't an event.
 */
export function parseAgentEvent(value: unknown): AgentEvent | null {
  if (!isRecord(value)) return null
  const event = value as unknown as AgentEvent
  if (oneOf(event.type, AGENT_EVENT_TYPES, "unknown") === "unknown") {
    return { type: "unknown" }
  }
  switch (event.type) {
    case "item.upsert": {
      const item = parseItem(event.item)
      return item ? { ...event, item } : null
    }
    case "turn.completed": {
      const next = {
        ...event,
        stop_reason: oneOf(event.stop_reason, STOP_REASONS, "other"),
      }
      if (event.failure) next.failure = normalizeFailure(event.failure)
      return next
    }
    case "session.patch": {
      const patch = parseSessionPatch(event.patch)
      return patch ? { ...event, patch } : null
    }
    case "request.open": {
      const request = parseRequest(event.request)
      return request ? { ...event, request } : null
    }
    case "request.resolved":
      if (event.origin === undefined) return event
      return { ...event, origin: parseAnswerOrigin(event.origin) }
    case "request.withdrawn":
      return { ...event, cause: parseCancelCause(event.cause) }
    default:
      return event
  }
}

/** An envelope whose event went through `parseAgentEvent`. */
export function parseEventEnvelope(value: unknown): EventEnvelope | null {
  if (!isRecord(value)) return null
  const { seq, connection_id } = value
  if (typeof seq !== "number" || typeof connection_id !== "string") return null
  const event = parseAgentEvent(value)
  return event ? { ...event, seq, connection_id } : null
}
