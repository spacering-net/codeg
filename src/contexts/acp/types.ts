"use client"

// Per-connection state types (a transcript's are in `@/lib/agent-contract`).

import type {
  AgentType,
  AskDelegate,
  AsyncTaskRecord,
  BackgroundOutstandingTask,
  AvailableCommandInfo,
  ConfigStaleKind,
  ConnectionStatus,
  SessionConfigOptionInfo,
  SessionFailureRecord,
  SessionModeStateInfo,
  SessionUsageUpdateInfo,
  PromptCapabilitiesInfo,
  RemoteControlInfo,
  UserMessageBlock,
} from "@/lib/types"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { ToolApprovalMap } from "@/lib/activity/approval"
import type { AcpErrorLevel } from "@/lib/acp-error-presentation"

// ── Shared types (re-exported for consumers) ──

/** In-flight user prompt carried on a connection (from a `user_message` event
 *  or a snapshot's `pending_user_message`). Mirrored into the runtime as a
 *  synthesized user turn for cross-client VIEWERS so they see the sender's
 *  message (the sender renders its own optimistic turn and ignores it). */
export interface PendingUserMessage {
  messageId: string
  blocks: UserMessageBlock[]
}

export interface ClaudeApiRetryState {
  sessionId: string
  attempt: number | null
  maxRetries: number | null
  error: string | null
  errorStatus: number | null
  retryDelayMs: number | null
  /**
   * Whether the SOURCE reports error text for a retry at all — not whether this
   * particular record carries it.
   *
   * Claude's `api_retry` and codex's `_meta.codex.error` both do, and a missing
   * `error` there means "we didn't catch the cause this time", which is what
   * `claudeApiRetry.fallbackError` covers. pi (#525) reports no cause at any
   * time — only the counters — so the fallback would assert an authentication
   * failure that never happened. False makes the banner render from the
   * counters alone instead of inventing a reason.
   */
  reportsError: boolean
}

// ── Per-connection state ──

export interface ConnectionState {
  connectionId: string
  contextKey: string
  agentType: AgentType
  /** The source a draft's connect asked for, picked by hand. Absent for one
   *  picked by the rules, and for a conversation with a row (its row names
   *  it). */
  agentInstance?: AgentInstanceId | null
  workingDir: string | null
  status: ConnectionStatus
  promptCapabilities: PromptCapabilitiesInfo
  supportsFork: boolean
  /** Whether a sent message can be edited and resent in place
   *  (`_session/rewind`; see the `rewind_supported` event). */
  supportsRewind: boolean
  /** Whether that can put the files back, too. */
  rewindsFiles: boolean
  selectorsReady: boolean
  /**
   * The composer's pending mode pick on this connection (codeg#1179): a mode
   * the user picked for a persisted conversation, which the tab applies at
   * its next send. Recorded by the backend (`acp_set_composer_mode`), carried
   * on the snapshot, cleared by the backend once the agent's mode reached it.
   * Absent / `null` when there is none.
   */
  composerModeId?: string | null
  /**
   * True while a draft's first send is being admitted (`beginFirstSend` →
   * `releaseFirstSend`): the surfaces disable the mode / option selectors so
   * the prompt runs with exactly what was showing at submit.
   */
  selectorsLocked?: boolean
  sessionId: string | null
  modes: SessionModeStateInfo | null
  configOptions: SessionConfigOptionInfo[] | null
  /** While picks the agent hasn't answered are laid over them in
   *  `configOptions`: the options as it last sent them, for one it refuses. */
  agentConfigOptions?: SessionConfigOptionInfo[] | null
  availableCommands: AvailableCommandInfo[] | null
  usage: SessionUsageUpdateInfo | null
  /**
   * The prompt the agent predicts the user will send next (claude-agent-acp
   * 0.92.0), offered as gray text in the empty composer, where Tab fills it in.
   * Set by `prompt_suggestion`, withdrawn by its `null`, and cleared when a
   * prompt starts (STATUS_CHANGED → prompting): it predicted that prompt. The
   * backend keeps the same value for the snapshot.
   */
  promptSuggestion: string | null
  /**
   * Claude Code's Remote Control while it is on (claude-agent-acp 0.93.0's
   * `/remote-control`): the session can be continued from claude.ai/code or a
   * phone for as long as the agent CLI runs. Set by `remote_control`, cleared
   * by its `null`, by a fork (codeg closes the session it leaves) and when the
   * connection goes. While it is set the idle sweep leaves the connection
   * alone — unless it started with the session on its own (`at_startup`,
   * 0.113.0). The backend keeps the same value for the snapshot.
   */
  remoteControl: RemoteControlInfo | null
  /**
   * The usage-limits report this session's own login draws on (its passive
   * binding; an extension's `session.open.before` may have moved it off the
   * configured login). Set by `usage_limits_report`, once per connection;
   * absent or `null` while there is none. The composer's limits follow it.
   */
  usageReportId?: string | null
  /** In-flight user prompt for the current turn — set from a `user_message`
   *  event or a snapshot's `pending_user_message`. A VIEWER mirrors this into
   *  the runtime as a synthesized user turn; `null` outside an active turn. */
  pendingUserMessage: PendingUserMessage | null
  /**
   * Feedback-note ids the running turn took in as mid-turn messages, i.e. the
   * ones now rendered as user messages in the transcript. The notes list
   * above the composer reads this to drop their strips: one message shows in
   * exactly one place. Reset at the start of every turn.
   *
   * The reducer is the single decider — a note it could NOT adopt (it arrived
   * out of turn) is absent here, so its strip stays. Deriving this in the
   * notes hook instead would race the reducer's own view of the status and
   * could leave a message showing nowhere at all.
   */
  steeredMessageIds: string[]
  /** What the assistant that dispatched this session answers here for the
   *  owner (personal agent 7.3.1): its questions and plan approvals are not
   *  notified here — one it forwards to the owner is the assistant's own
   *  notification (1.13). Set from an `ask_delegate` event or a snapshot's
   *  `ask_delegate`. */
  askDelegate?: AskDelegate | null
  claudeApiRetry: ClaudeApiRetryState | null
  /** AIR typed session failure table (see `lib/session-failures.ts` for the
   *  merge/settle contract). Retained resolved — entries double as per-id
   *  revision watermarks; the banner splits active from resolved itself. */
  sessionFailures: SessionFailureRecord[]
  /**
   * This connection's answered permission requests, by tool call id: what the
   * transcript draws as a chip on each call's row. Set by `tool_approval` and
   * merged from a snapshot's `tool_approvals` (`mergeToolApprovals`: the later
   * decision per call wins, so a stale snapshot can only add). Kept for the
   * connection's life, not per turn — a finished turn's rows keep their chips,
   * and the reloaded history carries the backend's stored copy as well.
   */
  toolApprovals: ToolApprovalMap
  /** AIR async tasks — Claude's background shells / workflows / monitors (see
   *  `lib/async-tasks.ts` for the merge contract). Retained after they settle,
   *  because the adapter keeps revising a finished task; the composer's
   *  running list takes the live ones itself (`lib/live-runs.ts`). */
  asyncTasks: AsyncTaskRecord[]
  /**
   * One-line localized message for this session's current turn / connection
   * error — what the connection-status popover shows. Only `session`-kind
   * codes land here (see `routeAcpError`): the verdict on a click (a refused
   * mode switch, a dropped image) is a notification and nothing more. The
   * error itself was notified when it happened; this is the state it left.
   * Cleared when the next prompt starts.
   */
  error: string | null
  /** `error` (red) or `warning` (amber) — how the popover tints `error`. */
  errorLevel: AcpErrorLevel
  /** The backend's code for `error`, when it gave one (e.g.
   *  `workspace_trust_declined`, which the composer offers a way out of).
   *  Meaningless while `error` is null. */
  errorCode?: string | null
  /**
   * Set when the agent rejected `session/load` in a way codeg cannot paper
   * over: no record of the session, the session/process died, or it is
   * archived. Distinct from `error` because the UI surfaces it inline in the
   * message list with reload / new-conversation actions, instead of as a
   * toast. Cleared on the next CONNECTION_CREATED for the same key, or by
   * CLEAR_ACP_LOAD_ERROR (Reload button).
   */
  loadError: string | null
  /**
   * A shell command that undoes the failure in `loadError`, when one exists
   * (today: `codex unarchive <id>` for an archived rollout). Kept beside the
   * localized message rather than only inside it so the banner can offer a
   * copy action — the message renders in a single-line ellipsized strip, and
   * a 36-char session id is exactly what gets truncated away. `null` whenever
   * there is nothing runnable to hand the user. Cleared with `loadError`.
   */
  loadErrorCommand: string | null
  /**
   * Highest `acp://event` envelope seq applied to this connection's state.
   * Used to dedup that stream against the live-session snapshot: a
   * HYDRATE_FROM_SNAPSHOT sets this to snapshot.event_seq, and incoming
   * envelopes with seq <= lastAppliedSeq are dropped as duplicates. (The
   * transcript follows `agent://event` and keeps its own cursor.)
   */
  lastAppliedSeq: number
  /**
   * True when this entry was synthesized for a backend connection that
   * was spawned by the delegation broker (not via a user-driven
   * `connect()`). Such entries piggy-back on the same reducer pipeline
   * as real connections so the child's status and transcript reach the
   * UI, but they MUST be hidden from any
   * user-facing connection list / picker, and they MUST NOT be reaped
   * by the idle sweep — their lifetime is governed by the parent's
   * delegation_started / delegation_completed events.
   */
  isDelegationChild: boolean
  /**
   * For delegation-child entries: the parent's `tool_use_id` that owns
   * this child. The delegation row uses this to resolve the child
   * connection state from its parent-side identifier. Null
   * for non-delegation connections.
   */
  parentToolUseId: string | null
  /**
   * For delegation-child entries: the parent connection that spawned
   * this child. Carried for diagnostic / cascade-cancel purposes; not
   * required for the rendering path. Null for non-delegation
   * connections.
   */
  parentConnectionId: string | null
  /**
   * True when this client did NOT spawn the backend connection but attached to
   * one another client already owns (cross-client live streaming, discovered
   * via `acp_find_connection_for_conversation`). A viewer is a NON-OWNING,
   * co-controlling client: it streams the same turn and MAY drive the shared
   * agent (sendPrompt/cancel target the owner's connection, serialized
   * server-side by its prompt_lock; turn-level concurrency rejection is a
   * tracked follow-up). The one hard invariant: on teardown a viewer MUST
   * detach (drop its attach subscription / reverse-map entry) and MUST NOT
   * `acpDisconnect` — that would kill the agent for the owner. Like
   * `isDelegationChild`, viewers are skipped by the idle sweep's disconnect
   * path. Distinct from `isDelegationChild` (broker-owned child bookkeeping);
   * a plain viewer is the lighter cousin with no delegation state.
   */
  isViewer: boolean
  /**
   * True when the agent's effective settings changed after this session was
   * spawned, so the running process is still on its launch-time config (env
   * vars / model provider / native config). Set from a `session_config_stale`
   * event or a hydrated snapshot; cleared when the user reverts the setting or
   * restarts the session via `reapplyConfig`. Drives the per-conversation
   * "restart to apply" banner.
   */
  configStale: boolean
  /** Which settings surface drifted, for the banner's wording. `null` when not stale. */
  configStaleKind: ConfigStaleKind | null
  /**
   * Launched-but-unresolved background tasks (async sub-agents / background
   * shells) on this connection, mirrored from `background_activity` events
   * (authoritative accounting lives in the backend transcript watcher).
   * The count itself is never rendered — it is a busy signal. Non-zero exempts
   * the connection from the frontend idle sweep and the unmount/preview
   * teardowns (killing the connection kills the agent CLI and the background
   * work with it), and marks a manual reconnect destructive so the status
   * popover warns before interrupting that work.
   */
  backgroundOutstanding: number
  /**
   * The same tasks one by one, mirrored from the event's `outstanding_tasks`
   * (and the snapshot's `background_outstanding_tasks`): the composer's
   * running list reads the background sub-agents still running after their
   * turn ended from here — the launch cards can't say, a transcript can't tell
   * a live task from a dead one. Every event carries the whole set, so each
   * one replaces it.
   */
  backgroundTasks: readonly BackgroundOutstandingTask[]
  /**
   * Child connection ids of the codeg delegations (`delegate_to_agent`) this
   * connection still has running, mirrored from the backend's
   * `delegated_children`: added and dropped by `delegation_child_running`,
   * recovered from the snapshot by a client that attaches mid-delegation.
   * Every delegation, including one with no card (its parent tool call could
   * not be identified, so `delegation_started` never names it). A busy signal
   * like `backgroundOutstanding`: an async delegation outlives the turn that
   * started it, and the backend cancels every sub-agent a parent has in flight
   * when the parent goes.
   */
  delegatedChildren: string[]
  /**
   * Whether a turn has run on this connection: it has been `prompting` at
   * least once, or the snapshot it was hydrated from says one has (it is
   * mid-turn, or a prompt has linked it to its conversation row, which the
   * backend does at the first prompt). Never goes back to `false`.
   *
   * Until then, whatever the agent sends outside a turn is its start-up output
   * and not a turn of its own. Never rendered.
   */
  hasPrompted: boolean
  /**
   * Client-local: the user dismissed (X) the stale banner for the CURRENT
   * drift. Hides the banner without touching the underlying `configStale`
   * state. Reset to `false` whenever a fresh `session_config_stale` arrives (a
   * new change re-shows the banner) and on a new connection. Never sourced from
   * the snapshot — dismissal is per-client UI state.
   */
  configStaleDismissed: boolean
}

export type ConnectionsMap = Map<string, ConnectionState>
