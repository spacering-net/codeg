import type {
  ActiveDelegationState,
  AskDelegate,
  AsyncTaskRecord,
  BackgroundOutstandingTask,
  AvailableCommandInfo,
  ConfigStaleKind,
  ConnectionStatus,
  LiveSessionSnapshot,
  PromptCapabilitiesInfo,
  RemoteControlInfo,
  SessionConfigOptionInfo,
  SessionFailureRecord,
  SessionModeStateInfo,
  SessionUsageUpdateInfo,
  ToolApprovalInfo,
} from "@/lib/types"

import { routeAcpError, type AcpErrorLevel } from "@/lib/acp-error-presentation"
import type { PendingUserMessage } from "@/contexts/acp/types"

/**
 * Snapshot-derived subset of ConnectionState. Fields not present here
 * (claudeApiRetry, contextKey, agentType, workingDir) are frontend-only or set
 * elsewhere and must not be touched by HYDRATE_FROM_SNAPSHOT. What the
 * transcript shows — the reply in progress, open requests — is not here: it
 * comes from the connection's `TranscriptSnapshot` (`getTranscriptSnapshot`).
 */
export interface SnapshotPatch {
  // Carries the snapshot's source connection_id so the reducer can reject
  // applying it when the connection at the target contextKey was
  // disconnected and replaced (different connectionId) between the
  // snapshot fetch start and its async response. Without this guard the
  // eventSeq race window allows an old connection's snapshot to overwrite
  // a freshly-started replacement at the same contextKey.
  connectionId: string
  status: ConnectionStatus
  /** Whether a turn has run on the connection: it is mid-turn, or it is
   *  linked to its conversation row (`conversation_id`), which the backend
   *  does at the connection's first prompt (or a fork), never at connect.
   *  Latched in `ConnectionState.hasPrompted`. */
  hasPrompted: boolean
  sessionId: string | null
  modes: SessionModeStateInfo | null
  configOptions: SessionConfigOptionInfo[] | null
  availableCommands: AvailableCommandInfo[] | null
  usage: SessionUsageUpdateInfo | null
  /** The follow-up prompt the agent last predicted, or `null`. Current state,
   *  like `usage`: applied on the fresh hydrate branch only. */
  promptSuggestion: string | null
  /** Claude Code's Remote Control while it is on, or `null`. Current state,
   *  like `usage`: applied on the fresh hydrate branch only. */
  remoteControl: RemoteControlInfo | null
  /** What the dispatching assistant answers here for the owner (7.3.1). */
  askDelegate?: AskDelegate | null
  /** In-flight user prompt carried by the snapshot, so a client attaching
   *  mid-turn can synthesize the user turn (Bug-2 / cross-client viewing).
   *  `null` when no turn is in flight. */
  pendingUserMessage: PendingUserMessage | null
  promptCapabilities: PromptCapabilitiesInfo | null
  selectorsReady: boolean
  /** The composer's pending mode pick on this connection, or `null`. */
  composerModeId: string | null
  supportsFork: boolean
  supportsRewind: boolean
  rewindsFiles: boolean
  /** The usage-limits report this session's own login draws on, or `null`.
   *  Set once per connection, so merged like the latched fields. */
  usageReportId?: string | null
  /** Whether the running session is on stale (launch-time) config — recovered
   *  from the snapshot so a reconnect/refresh/new tile sees the banner state
   *  that the one-shot `session_config_stale` event won't replay. */
  configStale: boolean
  configStaleKind: ConfigStaleKind | null
  /** Launched-but-unresolved background tasks carried by the snapshot, so a
   *  client attaching mid-episode recovers the sweep exemption the one-shot
   *  `background_activity` events won't replay. `0` when the server omitted
   *  the field. */
  backgroundOutstanding: number
  /** Those tasks one by one (`background_outstanding_tasks`), for the
   *  composer's running list. Empty when the server omitted the field. */
  backgroundTasks: readonly BackgroundOutstandingTask[]
  /** AIR typed session failure table carried by the snapshot — resolved
   *  entries and their revision watermarks included. MERGED into the in-memory
   *  table by the monotonic per-id rule (`mergeSessionFailures`) on BOTH
   *  hydrate branches: merging is idempotent and can only add or upgrade
   *  records, never clobber a fresher live one. `[]` when the server omitted
   *  the field. */
  sessionFailures: SessionFailureRecord[]
  /** The connection's recent approval records. Merged into the in-memory map
   *  on both hydrate branches by `mergeToolApprovals` (later decision per call
   *  wins, so it can only add). `[]` when the server omitted the field. */
  toolApprovals: ToolApprovalInfo[]
  /** AIR async tasks carried by the snapshot, already merged backend-side.
   *  Terminal rows included — they are the ids subsequent live deltas revise.
   *  `[]` when the server omitted the field. */
  asyncTasks: AsyncTaskRecord[]
  /** Latest ACP runtime error carried by the snapshot. `null` means none.
   *  Raw backend text here; the connections provider localizes it by
   *  `lastErrorCode` before hydrating, exactly as the live `error` event is. */
  lastError: string | null
  /** Stable code of `lastError` (e.g. `turn_failed_empty`), or `null`. */
  lastErrorCode: string | null
  /** How `lastError` is tinted — see `routeAcpError`. */
  lastErrorLevel: AcpErrorLevel
  eventSeq: number
  /** Live sub-agent delegations carried by the snapshot. Consumed directly at
   *  the attach call sites to re-seed `DelegationProvider` bindings (see
   *  `seedDelegationsFromSnapshot`); the reducer does not store this on
   *  ConnectionState. `[]` when the server omitted the field. */
  activeDelegations: ActiveDelegationState[]
  /** Child connection ids of every running codeg delegation — the parent's
   *  busy signal (`ConnectionState.delegatedChildren`). `[]` when absent. */
  delegatedChildren: string[]
}

const DEFAULT_PROMPT_CAPS: PromptCapabilitiesInfo = {
  image: false,
  audio: false,
  embedded_context: false,
}

export function denormalizeSnapshot(wire: LiveSessionSnapshot): SnapshotPatch {
  const lastError = normalizeSnapshotLastError(wire.last_error)
  const lastErrorCode = wire.last_error?.code?.trim() || null

  return {
    connectionId: wire.connection_id,
    status: wire.status,
    hasPrompted: wire.status === "prompting" || wire.conversation_id != null,
    sessionId: wire.external_id,
    modes: wire.modes,
    configOptions: wire.config_options,
    availableCommands: wire.available_commands ?? null,
    usage: wire.usage,
    promptSuggestion: wire.prompt_suggestion ?? null,
    remoteControl: wire.remote_control
      ? {
          session_url: wire.remote_control.session_url ?? null,
          ...(wire.remote_control.at_startup ? { at_startup: true } : {}),
        }
      : null,
    askDelegate: wire.ask_delegate ?? null,
    pendingUserMessage: wire.pending_user_message
      ? {
          messageId: wire.pending_user_message.message_id,
          blocks: wire.pending_user_message.blocks,
        }
      : null,
    promptCapabilities: wire.prompt_capabilities ?? DEFAULT_PROMPT_CAPS,
    selectorsReady: wire.selectors_ready,
    composerModeId: wire.composer_mode_id ?? null,
    supportsFork: wire.fork_supported,
    supportsRewind: wire.rewind_supported ?? false,
    rewindsFiles: wire.rewind_files ?? false,
    usageReportId: wire.usage_report_id ?? null,
    configStale: wire.config_stale ?? false,
    configStaleKind: wire.config_stale_kind ?? null,
    backgroundOutstanding: wire.background_outstanding ?? 0,
    backgroundTasks: wire.background_outstanding_tasks ?? [],
    sessionFailures: wire.session_failures ?? [],
    toolApprovals: wire.tool_approvals ?? [],
    asyncTasks: wire.async_tasks ?? [],
    lastError,
    lastErrorCode,
    lastErrorLevel: routeAcpError(lastErrorCode).level,
    eventSeq: wire.event_seq,
    activeDelegations: wire.active_delegations ?? [],
    delegatedChildren: wire.delegated_children ?? [],
  }
}

function normalizeSnapshotLastError(
  lastError: LiveSessionSnapshot["last_error"]
): string | null {
  const message =
    lastError && typeof lastError.message === "string"
      ? lastError.message.trim()
      : ""
  return message || null
}
