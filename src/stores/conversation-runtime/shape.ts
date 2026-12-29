// Store shape: the per-conversation session, the timeline view, the actions.

import type {
  AgentEvent,
  AgentInstanceId,
  Item,
  ItemId,
  MoveMethod,
  TurnId,
  TurnSummary,
} from "@/lib/agent-contract"
import type { InstanceId } from "@/lib/extensions/types.gen"
import type {
  DbConversationDetail,
  FeedbackRewrite,
  MessageTurn,
  SessionStats,
} from "@/lib/types"
import type { ClientTranscript } from "@/stores/conversation-runtime/transcript"

export type ConversationSyncState = "idle" | "awaiting_persist"

/** Why a transcript, or the conversation's row, could not be loaded. */
export interface TranscriptFailure {
  /** The backend has no such command: an older Codeg on a remote host. Asking
   *  again can't help, updating that Codeg does. */
  unsupported: boolean
  /** The failure's own words. */
  message: string
}

/** What became of a load: `null` once what it asked for is shown,
 *  `"cancelled"` if it never will be, as a newer load took its place or the
 *  connection it read from ended. */
export type LoadOutcome = TranscriptFailure | "cancelled" | null

/**
 * Default tail window of a cold detail load (the conversation's summary and
 * stats; the message list reads the transcript). The server clamps it to
 * 1..=500.
 */
export const TAIL_TURNS_DEFAULT = 120

/** Another agent the conversation goes on with from a message that is on its
 *  way, as far as that is known before it does. */
export interface ComingSwitch {
  from: AgentInstanceId
  to: AgentInstanceId
  /** How much goes along; `null`: not known yet. */
  method: MoveMethod | null
  /** The model it goes on with; `null`: not known yet. */
  model: string | null
}

/** A prompt this client sent. */
export interface OptimisticTurn extends MessageTurn {
  /** It takes the conversation to another agent. */
  coming?: ComingSwitch
}

export interface ConversationRuntimeSession {
  conversationId: number
  externalId: string | null

  // The DB row id behind this runtime session, when it differs from the
  // session key. A conversation started as a new-chat draft keeps its
  // virtual (negative) `conversationId` as the runtime key for the tab's
  // whole life, while the real row is created on first send — any fetch on
  // behalf of this session must use THIS id, or the backend is asked for a
  // conversation that doesn't exist. Null until bound; for sessions keyed by
  // a real DB id the key itself is the fallback.
  dbConversationId: number | null

  // The conversation row: its summary, title and stats (cold open only).
  detail: DbConversationDetail | null
  detailLoading: boolean
  detailError: string | null

  // ACP `session/load` failed in a way codeg cannot paper over. Set by the
  // connections layer via setAcpLoadError; cleared by the user pressing
  // Reload, by a successful detail refetch, or when a new ACP session takes
  // over.
  acpLoadError: string | null

  /**
   * What the message list shows: a live connection's `TranscriptSnapshot`
   * with its `agent://event`s applied on top, or — with no live connection —
   * the conversation's history read through the same shapes. `null` until
   * the first one lands.
   */
  transcript: ClientTranscript | null
  /** A transcript this one took the place of knew of several agents, which
   *  this one needn't show any more (`knowsSeveralAgents`). */
  severalAgents?: true
  transcriptLoading: boolean
  transcriptError: TranscriptFailure | null

  // A page of older turns is being read (drives the loader row and the
  // single-flight guard).
  loadingOlderTurns: boolean

  // Monotonic counter bumped on every SUCCESSFUL older-page prepend. The
  // virtualized thread derives virtua's `shift` flag from this explicit
  // signal instead of guessing from item keys.
  olderTurnsPrependEpoch: number

  /**
   * The prompts this client sent, shown until the transcript holds the
   * `user_message` they became: matched by its `op_id`, which is the id the
   * composer sent the prompt under (`MessageTurn.id`, the `clientMessageId`).
   */
  optimisticTurns: OptimisticTurn[]
  /** The prompts that went out, but whose turns ended without them in the
   *  transcript, by turn: shown above it until it has one. On their way no
   *  more, they hold nothing up. */
  leftOutPrompts?: ReadonlyMap<TurnId, Item>

  // Sync
  syncState: ConversationSyncState
  activeTurnToken: string | null

  // Session-level stats (token usage, context window, etc.)
  sessionStats: SessionStats | null

  // Cleanup
  pendingCleanup: boolean

  /** The extension that sent each prompt an extension sent (plan deltas D4),
   *  by the prompt's message id (its `op_id`). Live only. */
  promptSenders?: ReadonlyMap<string, InstanceId>
  /** The send id of each prompt an extension rewrote, by its message id. */
  promptSendIds?: ReadonlyMap<string, string>
  /** What is known of each rewritten prompt, by send id. */
  promptRewrites?: ReadonlyMap<string, PromptRewriteRecord>
}

/** A prompt an extension rewrote, as this session knows it. */
export interface PromptRewriteRecord {
  /** The extensions that rewrote it, in chain order; empty while unknown. */
  extensions: InstanceId[]
  /** What the user sent: `undefined` until asked for, `null` when Codeg
   *  holds no original for it (`acp_get_prompt_original` answered nothing). */
  original?: string | null
}

/** What a `user_message` / `prompt_rewritten` echo says about where its
 *  prompt came from and what happened to it (`notePromptMarks`). */
export interface ViewerUserTurnMarks {
  /** Sent by this extension (`user_message.origin`, plan deltas D4). */
  sentBy?: InstanceId | null
  /** Rewritten by extensions (`prompt_rewritten`): the echo's blocks are the
   *  approved display copy, which takes the place of the optimistic copy. */
  rewrite?: { sendId: string; extensions: InstanceId[] } | null
  /** The echo of a held prompt this client sent by its handle: the echo's
   *  blocks — what was actually sent — take the place of the display copy
   *  shown meanwhile. */
  replacesCopy?: boolean
}

/** The extension traces a user turn shows (`promptExtensionMarkOf`). */
export interface PromptExtensionMark {
  /** The extension that sent the prompt. */
  sentBy: InstanceId | null
  /** The extensions that rewrote it; `null` when it was not rewritten, or
   *  when the rewrite cannot be found again (nothing is guessed). */
  rewrittenBy: InstanceId[] | null
  /** Its send id, to ask for the original by. */
  sendId: string | null
  /** The original, when it was asked for (see `PromptRewriteRecord`). */
  original: string | null | undefined
}

/**
 * One turn of the message list: every item of the turn, top-level and
 * nested, in transcript order.
 */
export interface TimelineTurnView {
  /** The turn id; `pre:<first item id>` for items before the first turn;
   *  `optimistic:<message id>` for a prompt the transcript doesn't hold yet.
   *  Stable while the turn runs and after it ends. */
  key: string
  turn: TurnSummary | null
  items: Item[]
  /** The turn is the session's running turn. */
  live: boolean
  /** The switch the prompt on its way makes, shown above it; absent once the
   *  transcript has its `segment_boundary`. */
  coming?: ComingSwitch
}

export interface ConversationRuntimeState {
  byConversationId: Map<number, ConversationRuntimeSession>
  conversationIdByExternalId: Map<string, number>
}

export const initialState: ConversationRuntimeState = {
  byConversationId: new Map(),
  conversationIdByExternalId: new Map(),
}

/** One envelope's event with its `seq`, as the intake hands a batch over. */
export interface AgentEventBatchEntry {
  seq: number
  event: AgentEvent
}

// ─────────────────────────────────────────────────────────────────────────
// Store wiring
// ─────────────────────────────────────────────────────────────────────────

export interface RuntimeActions {
  /** Load the conversation's row (summary, title, stats) and, unless one is
   *  already shown or on its way, its transcript. */
  fetchDetail: (conversationId: number) => void
  /** Read the row and the transcript again. Resolves once both are done, with
   *  the failure of either, else `"cancelled"` if either was. What was shown
   *  before stays unless what was asked for landed. */
  refetchDetail: (conversationId: number) => Promise<LoadOutcome>
  /**
   * (Re)load the transcript: the live connection's snapshot when the
   * conversation follows one (`setLiveTranscriptDriver`), else its history.
   * Resolves once done, with what became of it.
   */
  loadTranscript: (conversationId: number) => Promise<LoadOutcome>
  /** Show `transcript` (a snapshot the intake loaded). */
  setTranscript: (conversationId: number, transcript: ClientTranscript) => void
  /** The snapshot of the connection the conversation follows could not be
   *  loaded. Recorded only where nothing else is shown or on its way. */
  liveTranscriptFailed: (conversationId: number, error: unknown) => void
  /**
   * Apply a batch of `connectionId`'s events. Ignored unless the shown
   * transcript follows that connection (the intake loads its snapshot
   * first).
   */
  applyAgentEvents: (
    conversationId: number,
    connectionId: string,
    batch: readonly AgentEventBatchEntry[]
  ) => void
  /** Load the page of turns before the loaded ones and prepend it. A stale
   *  cursor reloads the transcript. Single-flight per conversation. */
  loadOlderTurns: (conversationId: number) => Promise<void>
  /**
   * Page older turns in until the turn at index `throughIndex` (counted from
   * the conversation's first) is loaded — the message navigator's jump to a
   * message above the window. Resolves whether it got there.
   */
  loadOlderTurnsThrough: (
    conversationId: number,
    throughIndex: number
  ) => Promise<boolean>
  /** Read trimmed (or out-of-step) items whole and put them in place. Asked
   *  while others are being read, they are read after those. */
  expandItems: (
    conversationId: number,
    itemIds: readonly ItemId[]
  ) => Promise<void>
  appendOptimisticTurn: (
    conversationId: number,
    turn: OptimisticTurn,
    turnToken: string
  ) => void
  /** Roll back an optimistic prompt (its send failed). `opts.alsoPromoted`
   *  is accepted for the callers that pass it; nothing is promoted any more. */
  removeOptimisticTurn: (
    conversationId: number,
    id: string,
    opts?: { alsoPromoted?: boolean }
  ) => void
  /** Take the message sent under `opId` off this view: the agent never wrote
   *  it down, and its text is back with the user. Its optimistic copy, or the
   *  `user_message` alone. */
  retractPrompt: (conversationId: number, opId: string) => void
  /** The message sent under `opId` went out, and the last turn, which was its
   *  own, ended without it: from an optimistic prompt to a left-out one. */
  settleLeftOutPrompt: (conversationId: number, opId: string) => void
  /** Drop the edited message (the `user_message` item `itemId`) and every
   *  item after it from the view: what its rewind cut from the agent's
   *  session, ahead of the `thread.truncate` that says so. Returns whether
   *  the message was found. */
  truncateAtTurn: (conversationId: number, itemId: ItemId) => boolean
  /** Record the extension traces a prompt's echo carries (`marks`), for the
   *  prompt sent under `messageId`; a rewrite's display copy takes the place
   *  of an optimistic copy (`blocks`). */
  notePromptMarks: (
    conversationId: number,
    messageId: string,
    marks: ViewerUserTurnMarks,
    blocks?: MessageTurn["blocks"]
  ) => void
  /**
   * Ask the backend for the original of rewritten prompt `sendId` ("view
   * original"; on a reload, also what tells which extensions rewrote it).
   * Once per send id; a failure leaves it unknown, to ask again later.
   */
  loadPromptOriginal: (conversationId: number, sendId: string) => Promise<void>
  /** A mid-turn note an extension rewrote, steered into the running turn:
   *  marks the user message it shows as (keyed by the note id), with the
   *  original the note carries. */
  noteSteerRewrite: (
    conversationId: number,
    noteId: string,
    rewrite: FeedbackRewrite
  ) => void
  setExternalId: (conversationId: number, externalId: string | null) => void
  setDbConversationId: (
    conversationId: number,
    dbConversationId: number | null
  ) => void
  setSyncState: (
    conversationId: number,
    syncState: ConversationSyncState
  ) => void
  migrateConversation: (
    fromConversationId: number,
    toConversationId: number
  ) => void
  setPendingCleanup: (conversationId: number, pendingCleanup: boolean) => void
  setAcpLoadError: (conversationId: number, error: string | null) => void
  removeConversation: (conversationId: number) => void
  reset: () => void
}

export interface ConversationRuntimeStore extends ConversationRuntimeState {
  actions: RuntimeActions
}

/** Shape returned by the `useConversationRuntime()` compatibility shim. */
export interface ConversationRuntimeContextValue extends RuntimeActions {
  getSession: (conversationId: number) => ConversationRuntimeSession | null
  getConversationIdByExternalId: (externalId: string) => number | null
}
