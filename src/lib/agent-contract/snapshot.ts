import {
  type SessionCapabilities,
  parseSessionCapabilities,
} from "./capabilities"
import { STOP_REASONS, type StopReason, type TurnOrigin } from "./event"
import { type Failure, normalizeFailure } from "./failure"
import { type JsonObject, isRecord, oneOf } from "./guards"
import type { CredentialBinding, ItemId, TurnId } from "./ids"
import type { AgentInstanceId } from "./instance"
import { type Item, parseItem } from "./item"
import { type ConfigOption, parseConfigOption } from "./option"
import { type AgentRequest, parseRequest } from "./request"
import { parsePickReason, type PickReason } from "./source"
import type {
  ContextUsage,
  RemoteControl,
  RetryStatus,
  SlashCommand,
} from "./session"

/** The most turns a `TranscriptSnapshot` carries of the most recent ones, or an
 *  older page asked for without a number. Either ends sooner once it holds a
 *  lot. */
export const TRANSCRIPT_TAIL_TURNS = 120

/** The turns a client asks for when it pages back to a place it knows, at
 *  least. */
export const TRANSCRIPT_PAGE_TURNS = 120

/**
 * A session's transcript as a client first loads it: the most recent logical
 * turns and their items (items from before the first turn count with it),
 * every open request, and the session state. Live events after `seq` apply on
 * top; `older` pages back through `TranscriptPage`s.
 */
export interface TranscriptSnapshot {
  /** The `seq` of the last event applied. */
  seq: number
  /** The window's turns, oldest first. */
  turns?: TurnSummary[]
  /** The window's items in transcript order. */
  items?: Item[]
  /**
   * Finished tool calls among `items` whose bulky payload (input, streamed
   * input, output, file changes, locations, `extra`) was left out to keep the
   * message within the wire budget. One that changed files or delegated keeps
   * what the message navigator lists of it.
   */
  trimmed?: ItemId[]
  /** Every open request, oldest first (not windowed). */
  open_requests?: AgentRequest[]
  session: SessionView
  /** Where the page before the window ends; absent at the first turn. */
  older?: OlderCursor
  /**
   * Present when `turns`, `items` and `trimmed` are only what changed after
   * the `SnapshotSince` it was asked with, and the window starts where that
   * says. Everything else is whole.
   */
  changes?: SnapshotChanges
}

/** How far a client already has a connection's transcript. A server that
 *  doesn't know it answers with the window all the same. */
export interface SnapshotSince {
  /** The `seq` of the last event it applied. */
  seq: number
  /** Where what it has starts, the pages before the window included; null or
   *  absent at the first turn. */
  older?: OlderCursor | null
}

/**
 * How the items and turns that changed fit into the window the client has:
 * its own without those and the `removed`, in the order they are in, and each
 * of those that changed at its place. A turn that is new comes last.
 */
export interface SnapshotChanges {
  /** The place in the window of each of the snapshot's `items`. */
  at?: number[]
  /** How many items the window has. A client that comes to another number,
   *  here or of the turns, loads the whole window. */
  items: number
  /** How many turns the window has. */
  turns: number
  /** Items that are not in the window any more. */
  removed?: ItemId[]
}

/** A page of turns before a window or an earlier page. */
export interface TranscriptPage {
  /** The `seq` of the last event applied when the page was cut. */
  seq: number
  turns?: TurnSummary[]
  items?: Item[]
  /** As `TranscriptSnapshot.trimmed`, for this page. */
  trimmed?: ItemId[]
  /** Where the page before this one ends; absent at the first turn. */
  older?: OlderCursor
}

/** The answer to asking for items by id, whole, as for the calls a snapshot or
 *  a page `trimmed`. */
export interface TranscriptItems {
  /** Those the answer has room for, in the order they were asked for: at least
   *  one, when any is there. */
  items?: Item[]
  /** Those it doesn't: to be asked for again. One that is in neither isn't in
   *  the transcript any more. */
  rest?: ItemId[]
}

/** One logical turn and how it ended. */
export interface TurnSummary {
  turn_id: TurnId
  /** The latest attempt (going on after its source stopped working starts the
   *  next one). */
  attempt: number
  /** Absent means `prompt`. */
  origin?: TurnOrigin
  /** How the turn ended; absent while it runs. */
  stop_reason?: StopReason
  failure?: Failure
}

/**
 * Session state outside the transcript: every `session.patch` applied in
 * order. A field never reported, or cleared, is absent.
 */
export interface SessionView {
  session_id?: string
  title?: string
  /** The option catalog; an empty list differs from never reported. */
  options?: ConfigOption[]
  /** The slash commands; an empty list differs from never reported. */
  commands?: SlashCommand[]
  capabilities?: SessionCapabilities
  context_usage?: ContextUsage
  credential_binding?: CredentialBinding
  instance?: AgentInstanceId
  picked?: PickReason
  retry?: RetryStatus
  prompt_suggestion?: string
  remote_control?: RemoteControl
  config_stale?: boolean
}

/**
 * The turns before a window or page: how many, and a fingerprint of their
 * ids. Clients pass it back as it came; a server that answers it as stale has
 * changed those turns, and the client reloads the snapshot.
 */
export interface OlderCursor {
  before: number
  prefix_hash: string
  /** How many of the user's messages those turns show, which the message
   *  navigator counts without loading them; absent for none. */
  user_messages?: number
}

/**
 * A snapshot with its turns, items, requests and session normalized; `null`
 * when `value` isn't one.
 */
export function parseTranscriptSnapshot(
  value: unknown
): TranscriptSnapshot | null {
  if (!isRecord(value) || typeof value.seq !== "number") return null
  const snapshot: TranscriptSnapshot = {
    ...(value as unknown as TranscriptSnapshot),
    ...parseWindow(value),
    session: parseSessionView(value.session),
  }
  if (Array.isArray(value.open_requests)) {
    snapshot.open_requests = value.open_requests
      .map(parseRequest)
      .filter((request): request is AgentRequest => request !== null)
  }
  return snapshot
}

/**
 * A page with its turns and items normalized; `null` when `value` isn't one.
 */
export function parseTranscriptPage(value: unknown): TranscriptPage | null {
  if (!isRecord(value) || typeof value.seq !== "number") return null
  return { ...(value as unknown as TranscriptPage), ...parseWindow(value) }
}

/** An answer with its items normalized; `null` when `value` isn't one. */
export function parseTranscriptItems(value: unknown): TranscriptItems | null {
  if (!isRecord(value)) return null
  const { items } = parseWindow(value)
  return { ...(value as unknown as TranscriptItems), ...(items && { items }) }
}

/** The turns and items of a snapshot or a page. */
type TurnWindow = Pick<TranscriptPage, "turns" | "items">

/** `value`'s turns and items, normalized when present. */
function parseWindow(value: JsonObject): TurnWindow {
  const parts: TurnWindow = {}
  if (Array.isArray(value.turns)) {
    parts.turns = value.turns.map(parseTurnSummary)
  }
  if (Array.isArray(value.items)) {
    parts.items = value.items
      .map(parseItem)
      .filter((item): item is Item => item !== null)
  }
  return parts
}

function parseTurnSummary(value: unknown): TurnSummary {
  const turn = value as TurnSummary
  const next: TurnSummary = { ...turn }
  if (turn.stop_reason !== undefined) {
    next.stop_reason = oneOf(turn.stop_reason, STOP_REASONS, "other")
  }
  if (turn.failure) next.failure = normalizeFailure(turn.failure)
  return next
}

/** A session view with its options and capabilities normalized. */
function parseSessionView(value: unknown): SessionView {
  if (!isRecord(value)) return {}
  const view = { ...(value as unknown as SessionView) }
  if (Array.isArray(value.options)) {
    view.options = value.options
      .map(parseConfigOption)
      .filter((option): option is ConfigOption => option !== null)
  }
  if (value.capabilities !== undefined) {
    view.capabilities = parseSessionCapabilities(value.capabilities)
  }
  if (value.picked !== undefined) view.picked = parsePickReason(value.picked)
  return view
}
