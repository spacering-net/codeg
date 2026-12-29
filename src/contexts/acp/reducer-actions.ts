"use client"

// The connections reducer's action union.

import type {
  AgentType,
  AskDelegate,
  AsyncTaskDelta,
  BackgroundOutstandingTask,
  AvailableCommandInfo,
  ConfigStaleKind,
  ConnectionStatus,
  ContentBlock,
  SessionConfigOptionInfo,
  SessionFailureRecord,
  SessionModeStateInfo,
  SessionUsageUpdateInfo,
  PromptCapabilitiesInfo,
  RemoteControlInfo,
  ToolApprovalInfo,
} from "@/lib/types"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { SessionFailureSettleScope } from "@/lib/session-failures"
import type { AcpErrorLevel } from "@/lib/acp-error-presentation"
import type { ClaudeApiRetryState } from "@/contexts/acp/types"

// ── Reducer actions ──

export type Action =
  | {
      type: "CONNECTION_CREATED"
      contextKey: string
      connectionId: string
      agentType: AgentType
      /** See `ConnectionState.agentInstance`. */
      agentInstance?: AgentInstanceId | null
      workingDir: string | null
      // Set when attaching to a connection another client owns (viewer).
      // Defaults to false (owner) when omitted.
      isViewer?: boolean
    }
  | {
      type: "HYDRATE_FROM_SNAPSHOT"
      contextKey: string
      patch: import("@/lib/snapshot-denormalize").SnapshotPatch
    }
  | { type: "CONNECTION_REMOVED"; contextKey: string }
  | { type: "REMOVE_ALL" }
  | { type: "REKEY_CONNECTION"; fromKey: string; toKey: string }
  | { type: "VIEWER_PROMOTED"; contextKey: string }
  | {
      type: "STATUS_CHANGED"
      contextKey: string
      status: ConnectionStatus
      /** The ending turn's stop reason, when `turn_complete` is what moved
       *  the status. */
      stopReason?: string
    }
  | {
      // One AIR typed session-failure upsert (`session_failure` event).
      // Merged monotonically by id+revision; see `lib/session-failures.ts`.
      type: "SESSION_FAILURE"
      contextKey: string
      record: SessionFailureRecord
    }
  | {
      // One AIR async-task delta (`async_task` event). PARTIAL — merged into
      // the task table by `lib/async-tasks.ts`; only a `spawned` delta creates.
      type: "ASYNC_TASK"
      contextKey: string
      delta: AsyncTaskDelta
    }
  | {
      // Lifecycle settle for the AIR failure table (mirrors
      // `SessionState::apply_event`). `retry_incidents` rides turn PROGRESS —
      // fresh output proves the adapter reconnected. `warnings` is dispatched
      // from the `turn_complete` handler on a CLEAN (`end_turn`) end only: a
      // cancelled/failed exit ended a turn that did NOT recover, so its
      // warnings must stay active.
      type: "SETTLE_SESSION_FAILURES"
      contextKey: string
      scope: SessionFailureSettleScope
    }
  | {
      // The user closed a strip. Client-local, like `DISMISS_CONFIG_STALE`.
      // Takes every id that strip stood for: the collapsed warning bar closes
      // its hidden siblings with it.
      type: "DISMISS_SESSION_FAILURES"
      contextKey: string
      ids: string[]
    }
  | {
      // Mirror of a `background_activity` event's `outstanding` count (the
      // backend transcript watcher's authoritative accounting) onto the
      // connection, where it gates the teardowns. No-op when the count didn't
      // change, so repeat events don't re-render connection consumers.
      type: "SET_BACKGROUND_OUTSTANDING"
      contextKey: string
      outstanding: number
      /** The event's `outstanding_tasks`, whole (absent on the wire = none). */
      tasks: readonly BackgroundOutstandingTask[]
    }
  | {
      // A codeg delegation this connection started began (`running`) or
      // finished. Idempotent, so a replayed event changes nothing.
      type: "DELEGATION_RUNNING"
      contextKey: string
      childConnectionId: string
      running: boolean
    }
  | {
      // What an answered permission request decided about its tool call
      // (`tool_approval` event), for the chip on that call's row.
      type: "TOOL_APPROVAL"
      contextKey: string
      approval: ToolApprovalInfo
    }
  | {
      type: "SET_ASK_DELEGATE"
      contextKey: string
      askDelegate: AskDelegate | null
    }
  | { type: "SESSION_STARTED"; contextKey: string; sessionId: string }
  | {
      type: "SESSION_MODES"
      contextKey: string
      modes: SessionModeStateInfo
    }
  | {
      type: "SESSION_CONFIG_OPTIONS"
      contextKey: string
      configOptions: SessionConfigOptionInfo[]
    }
  | {
      type: "CONFIG_STALE_CHANGED"
      contextKey: string
      stale: boolean
      kind: ConfigStaleKind
    }
  | {
      type: "DISMISS_CONFIG_STALE"
      contextKey: string
    }
  | {
      type: "SELECTORS_READY"
      contextKey: string
    }
  | {
      type: "PROMPT_CAPABILITIES"
      contextKey: string
      promptCapabilities: PromptCapabilitiesInfo
    }
  | {
      type: "FORK_SUPPORTED"
      contextKey: string
      supported: boolean
    }
  | {
      type: "REWIND_SUPPORTED"
      contextKey: string
      supported: boolean
      files: boolean
    }
  | { type: "MODE_CHANGED"; contextKey: string; modeId: string }
  | {
      type: "COMPOSER_MODE_CHANGED"
      contextKey: string
      modeId: string | null
    }
  | { type: "SELECTORS_LOCKED"; contextKey: string; locked: boolean }
  | {
      type: "CONFIG_OPTION_CHANGED"
      contextKey: string
      configId: string
      valueId: string
    }
  /** The picks the agent hasn't taken are taken back. */
  | { type: "CONFIG_OPTIONS_RESTORED"; contextKey: string }
  | {
      type: "STEERING_MESSAGE"
      contextKey: string
      id: string
      text: string
      /** The note's `created_at` (ISO) — see the `steering` block. */
      createdAt: string
      /** What the user sent, when it was more than plain text — see the
       *  `steering` block. Absent for a text-only steer. */
      blocks?: ContentBlock[] | null
    }
  | {
      type: "TURN_FAILED"
      contextKey: string
      message: string
      /** The agent's own words, as opposed to codeg's verdict. */
      fromAgent: boolean
      /** The failure record's category is `limit`. */
      limit?: boolean
      failedAt?: number
    }
  | {
      type: "CLAUDE_API_RETRY"
      contextKey: string
      retry: ClaudeApiRetryState | null
    }
  | {
      // A `session`-kind `error` event (see `routeAcpError`), localized.
      type: "ERROR"
      contextKey: string
      message: string
      level: AcpErrorLevel
      /** The event's code, if it had one. */
      code?: string | null
    }
  | {
      type: "ACP_LOAD_ERROR"
      contextKey: string
      message: string
      /** Runnable recovery for this failure, or null when there is none. */
      command?: string | null
    }
  | { type: "CLEAR_ACP_LOAD_ERROR"; contextKey: string }
  | {
      type: "AVAILABLE_COMMANDS"
      contextKey: string
      commands: AvailableCommandInfo[]
    }
  | {
      type: "USAGE_UPDATE"
      contextKey: string
      usage: SessionUsageUpdateInfo
    }
  | {
      type: "PROMPT_SUGGESTION"
      contextKey: string
      text: string | null
    }
  | {
      type: "REMOTE_CONTROL"
      contextKey: string
      remoteControl: RemoteControlInfo | null
    }
  | {
      type: "USAGE_LIMITS_REPORT"
      contextKey: string
      reportId: string
    }
  | {
      type: "EVENT_APPLIED"
      contextKey: string
      seq: number
    }
  | {
      /**
       * Synthesize a ConnectionState for a delegation-spawned child so
       * its acp://event stream lands in the reducer the same way a
       * user-driven connect() does. contextKey == connectionId for these
       * entries — the child has no user-facing tab to anchor a separate
       * key against.
       */
      type: "DELEGATION_CHILD_ATTACH"
      contextKey: string
      connectionId: string
      agentType: AgentType
      parentConnectionId: string
      parentToolUseId: string
    }
  | {
      /**
       * Remove the synthetic child entry once the delegation has wound
       * down (delegation_completed) and any grace window has elapsed.
       * No-op when the entry is already gone.
       */
      type: "DELEGATION_CHILD_DETACH"
      contextKey: string
    }
