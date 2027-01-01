"use client"

// The per-connection reducer (`connectionsReducer`) and its dispatch helper.

import {
  dismissSessionFailures,
  mergeSessionFailures,
  settleSessionFailures,
  upsertSessionFailure,
} from "@/lib/session-failures"
import {
  adoptUnknownAsyncTasks,
  mergeAsyncTasks,
  upsertAsyncTask,
} from "@/lib/async-tasks"
import {
  EMPTY_TOOL_APPROVALS,
  mergeToolApprovals,
} from "@/lib/activity/approval"
import { noteTurnFailure } from "@/lib/usage-limits/turn-failures"
import type { ConnectionsMap } from "@/contexts/acp/types"
import type { Action } from "@/contexts/acp/reducer-actions"
import {
  sameModes,
  samePromptCapabilities,
  modeOptionsPointedAt,
  modesFollowingModeOption,
  sameConfigOptions,
  sameCommands,
  nextConfigOptionKind,
  dedupeCommandsByName,
} from "@/contexts/acp/session-selectors"
import {
  EMPTY_AGENTS_AT_WORK,
  EMPTY_BACKGROUND_TASKS,
  sameAgentsAtWork,
  sameBackgroundTasks,
} from "@/contexts/acp/background"

/** Shared empty `steeredMessageIds`, so a turn that steers nothing (almost all
 *  of them) keeps a stable reference through `connRenderEqual`. */
const EMPTY_STEERED_MESSAGE_IDS: string[] = []

export function connectionsReducer(
  state: ConnectionsMap,
  action: Action
): ConnectionsMap {
  switch (action.type) {
    case "CONNECTION_CREATED": {
      const next = new Map(state)
      next.set(action.contextKey, {
        connectionId: action.connectionId,
        contextKey: action.contextKey,
        agentType: action.agentType,
        ...(action.agentInstance
          ? { agentInstance: action.agentInstance }
          : {}),
        workingDir: action.workingDir,
        status: "connecting",
        promptCapabilities: {
          image: false,
          audio: false,
          embedded_context: false,
        },
        supportsFork: false,
        supportsRewind: false,
        rewindsFiles: false,
        selectorsReady: false,
        sessionId: null,
        modes: null,
        configOptions: null,
        availableCommands: null,
        usage: null,
        promptSuggestion: null,
        remoteControl: null,
        pendingUserMessage: null,
        steeredMessageIds: EMPTY_STEERED_MESSAGE_IDS,
        claudeApiRetry: null,
        sessionFailures: [],
        toolApprovals: EMPTY_TOOL_APPROVALS,
        asyncTasks: [],
        error: null,
        errorLevel: "error",
        loadError: null,
        loadErrorCommand: null,
        lastAppliedSeq: 0,
        isDelegationChild: false,
        parentConnectionId: null,
        isViewer: action.isViewer ?? false,
        configStale: false,
        configStaleKind: null,
        configStaleDismissed: false,
        backgroundOutstanding: 0,
        backgroundTasks: EMPTY_BACKGROUND_TASKS,
        agentsAtWork: EMPTY_AGENTS_AT_WORK,
        agentsMail: false,
        agentsAsks: false,
        hasPrompted: false,
      })
      return next
    }

    case "DELEGATION_CHILD_ATTACH": {
      // Idempotent: attaching again must not blow away the live stream that
      // has already populated the entry.
      const existing = state.get(action.contextKey)
      if (existing && existing.connectionId === action.connectionId) {
        // Another parent, once its own went on in a new connection. One that
        // only views it takes it from no parent.
        if (
          existing.parentConnectionId === action.parentConnectionId ||
          action.parentConnectionId === action.connectionId
        ) {
          return state
        }
        const next = new Map(state)
        next.set(action.contextKey, {
          ...existing,
          parentConnectionId: action.parentConnectionId,
        })
        return next
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        connectionId: action.connectionId,
        contextKey: action.contextKey,
        agentType: action.agentType,
        workingDir: null,
        // It is already alive in the backend: treat it as connected so any
        // UI surface that gates on status reflects reality.
        status: "connected",
        promptCapabilities: {
          image: false,
          audio: false,
          embedded_context: false,
        },
        supportsFork: false,
        supportsRewind: false,
        rewindsFiles: false,
        selectorsReady: true,
        sessionId: null,
        modes: null,
        configOptions: null,
        availableCommands: null,
        usage: null,
        promptSuggestion: null,
        remoteControl: null,
        pendingUserMessage: null,
        steeredMessageIds: EMPTY_STEERED_MESSAGE_IDS,
        claudeApiRetry: null,
        sessionFailures: [],
        toolApprovals: EMPTY_TOOL_APPROVALS,
        asyncTasks: [],
        error: null,
        errorLevel: "error",
        loadError: null,
        loadErrorCommand: null,
        lastAppliedSeq: 0,
        isDelegationChild: true,
        parentConnectionId: action.parentConnectionId,
        isViewer: false,
        configStale: false,
        configStaleKind: null,
        configStaleDismissed: false,
        backgroundOutstanding: 0,
        backgroundTasks: EMPTY_BACKGROUND_TASKS,
        agentsAtWork: EMPTY_AGENTS_AT_WORK,
        agentsMail: false,
        agentsAsks: false,
        hasPrompted: false,
      })
      return next
    }

    case "DELEGATION_CHILD_DETACH": {
      const existing = state.get(action.contextKey)
      if (!existing || !existing.isDelegationChild) return state
      const next = new Map(state)
      next.delete(action.contextKey)
      return next
    }

    case "HYDRATE_FROM_SNAPSHOT": {
      const current = state.get(action.contextKey)
      if (!current) return state
      // Identity guard: the connection at this contextKey may have been
      // disconnected and replaced between the snapshot fetch firing and
      // its async response. eventSeq alone is not enough — a stale snapshot
      // from connection A (high seq) would otherwise overwrite a fresh
      // connection B (lastAppliedSeq=0) at the same contextKey.
      if (current.connectionId !== action.patch.connectionId) return state

      // Latched-once / fill-null fields are always safe to merge, even when
      // the snapshot is stale by event_seq. Their producing events
      // (`selectors_ready`, `fork_supported`, `session_modes`,
      // `session_config_options`, `available_commands`, `prompt_capabilities`)
      // typically fire only once during the initial handshake, so the
      // snapshot is the only recovery path after a refresh that missed the
      // original live event. Without this, a mid-stream browser refresh
      // races the snapshot fetch against new live events: they
      // advance lastAppliedSeq past the snapshot's event_seq, the
      // outer guard rejects the patch, and `selectorsReady` never recovers
      // — leaving the bottom status bar stuck on "正在初始化 xxx 会话".
      const mergedSelectorsReady =
        action.patch.selectorsReady || current.selectorsReady
      const mergedSupportsFork =
        action.patch.supportsFork || current.supportsFork
      const mergedSupportsRewind =
        action.patch.supportsRewind || current.supportsRewind
      const mergedRewindsFiles =
        action.patch.rewindsFiles || current.rewindsFiles
      // Fill-null like `modes`: set once per connection, by an event a
      // refresh may have missed.
      const mergedUsageReportId =
        current.usageReportId ?? action.patch.usageReportId ?? null
      const mergedModes = current.modes ?? action.patch.modes
      const mergedConfigOptions =
        current.configOptions ?? action.patch.configOptions
      const mergedAvailableCommands =
        current.availableCommands ?? action.patch.availableCommands
      const mergedPromptCapabilities =
        action.patch.promptCapabilities ?? current.promptCapabilities
      // Latched like `selectorsReady`: a turn that ran stays run, however old
      // the snapshot that reports it.
      const mergedHasPrompted = action.patch.hasPrompted || current.hasPrompted

      // Race guard: the snapshot may have been generated BEFORE events
      // that have since arrived and been applied to in-memory state.
      // Mutable fields (status, sessionId, usage, error) are fresher in memory than in the snapshot and must NOT
      // be overwritten — but the latched/fill-null fields above are still
      // applied so the once-per-lifetime bits can recover. `error` in
      // particular is cleared on a new prompt (STATUS_CHANGED → prompting), so
      // folding a stale snapshot's `lastError` back in here would resurrect an
      // error the current turn already cleared; it is recovered on the fresh
      // path below instead.
      // AIR failure records merge on BOTH branches: the per-id monotonic rule
      // is idempotent and can only add or upgrade entries, never clobber a
      // fresher live one — so even a stale-by-eventSeq snapshot may safely
      // contribute records this client attached too late to see live.
      const mergedSessionFailures = mergeSessionFailures(
        current.sessionFailures,
        action.patch.sessionFailures
      )
      // Approval records merge on both branches too, by the same reasoning:
      // the later decision per call wins, so even a stale snapshot can only
      // add calls this client attached too late to see answered.
      const mergedToolApprovals = mergeToolApprovals(
        current.toolApprovals,
        action.patch.toolApprovals
      )
      // Async tasks contribute on both branches — a client that attached
      // mid-episode has no other way to learn about work already running — but
      // NOT by the same rule, because the rows carry no revision. On the fresh
      // branch the snapshot is the backend's merge of every delta up to a seq
      // this client hasn't reached, so replacing by id is right. On the stale
      // branch it predates deltas already applied here, and replacing would
      // walk a task the client watched finish back to `running` with no live
      // event left to correct it. There it may only ADD ids we don't have.
      //
      // Both branches are additionally gated on the snapshot describing the
      // SESSION we are on. The rows are session-scoped and the fork transition
      // clears them, but a snapshot fetch that started before the fork can land
      // after it — a viewer hydrating while the owner's route consumed the fork
      // event is the ordinary way there — and would re-add rows whose terminal
      // frames now publish on a session id this connection has left. Nothing
      // would ever settle them: no live event, no valid stop target, and a live
      // row defers the idle sweep. The same identity-guard shape as the
      // `connectionId` check above, one level down.
      const sameSession =
        action.patch.sessionId === null ||
        current.sessionId === null ||
        action.patch.sessionId === current.sessionId
      const isStaleSnapshot = action.patch.eventSeq <= current.lastAppliedSeq
      const mergedAsyncTasks = !sameSession
        ? current.asyncTasks
        : isStaleSnapshot
          ? adoptUnknownAsyncTasks(current.asyncTasks, action.patch.asyncTasks)
          : mergeAsyncTasks(current.asyncTasks, action.patch.asyncTasks)

      if (isStaleSnapshot) {
        if (
          mergedSelectorsReady === current.selectorsReady &&
          mergedSupportsFork === current.supportsFork &&
          mergedSupportsRewind === current.supportsRewind &&
          mergedRewindsFiles === current.rewindsFiles &&
          mergedUsageReportId === (current.usageReportId ?? null) &&
          mergedModes === current.modes &&
          mergedConfigOptions === current.configOptions &&
          mergedAvailableCommands === current.availableCommands &&
          mergedPromptCapabilities === current.promptCapabilities &&
          mergedHasPrompted === current.hasPrompted &&
          mergedSessionFailures === current.sessionFailures &&
          mergedToolApprovals === current.toolApprovals &&
          mergedAsyncTasks === current.asyncTasks
        ) {
          return state
        }
        const next = new Map(state)
        next.set(action.contextKey, {
          ...current,
          modes: mergedModes,
          configOptions: mergedConfigOptions,
          availableCommands: mergedAvailableCommands,
          promptCapabilities: mergedPromptCapabilities,
          selectorsReady: mergedSelectorsReady,
          supportsFork: mergedSupportsFork,
          supportsRewind: mergedSupportsRewind,
          rewindsFiles: mergedRewindsFiles,
          usageReportId: mergedUsageReportId,
          hasPrompted: mergedHasPrompted,
          sessionFailures: mergedSessionFailures,
          toolApprovals: mergedToolApprovals,
          asyncTasks: mergedAsyncTasks,
        })
        return next
      }

      const next = new Map(state)
      next.set(action.contextKey, {
        ...current,
        status: action.patch.status,
        sessionId: action.patch.sessionId,
        modes: action.patch.modes,
        configOptions: action.patch.configOptions,
        agentConfigOptions: null,
        availableCommands: action.patch.availableCommands,
        usage: action.patch.usage,
        // Current state like `usage`; a stale snapshot never reaches here, so
        // it cannot bring back a prediction a later prompt already spent.
        promptSuggestion: action.patch.promptSuggestion,
        remoteControl: action.patch.remoteControl,
        askDelegate: action.patch.askDelegate ?? null,
        pendingUserMessage: action.patch.pendingUserMessage,
        promptCapabilities: mergedPromptCapabilities,
        selectorsReady: mergedSelectorsReady,
        // Current state like `status`: the backend's recorded composer pick.
        composerModeId: action.patch.composerModeId,
        supportsFork: mergedSupportsFork,
        supportsRewind: mergedSupportsRewind,
        rewindsFiles: mergedRewindsFiles,
        usageReportId: mergedUsageReportId,
        hasPrompted: mergedHasPrompted,
        // Staleness is a current-state field (like status): apply the snapshot's
        // value on the fresh path. `configStaleDismissed` is client-local and
        // preserved via `...current`.
        configStale: action.patch.configStale,
        configStaleKind: action.patch.configStaleKind,
        // Current-state field like `status`: a client attaching mid-episode
        // recovers the pending-background count the one-shot events won't
        // replay for it, so its teardown gates hold.
        backgroundOutstanding: action.patch.backgroundOutstanding,
        backgroundTasks: action.patch.backgroundTasks,
        // Current state too, and the only way a client that attaches while
        // they work learns of them: the event comes only as they change.
        agentsAtWork: sameAgentsAtWork(
          current.agentsAtWork,
          action.patch.agentsAtWork
        )
          ? current.agentsAtWork
          : action.patch.agentsAtWork,
        agentsMail: action.patch.agentsMail,
        agentsAsks: action.patch.agentsAsks,
        sessionFailures: mergedSessionFailures,
        toolApprovals: mergedToolApprovals,
        asyncTasks: mergedAsyncTasks,
        // Current state, like `status`: the session's error as the backend
        // holds it. Never a notification — that fired when it happened.
        error: action.patch.lastError,
        errorLevel: action.patch.lastErrorLevel,
        lastAppliedSeq: action.patch.eventSeq,
      })
      return next
    }

    case "EVENT_APPLIED": {
      const current = state.get(action.contextKey)
      if (!current) return state
      // Idempotent: only advances if the new seq is strictly higher.
      if (action.seq <= current.lastAppliedSeq) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...current,
        lastAppliedSeq: action.seq,
      })
      return next
    }

    case "CONNECTION_REMOVED": {
      const next = new Map(state)
      next.delete(action.contextKey)
      return next
    }

    case "REMOVE_ALL":
      return new Map()

    case "VIEWER_PROMOTED": {
      const conn = state.get(action.contextKey)
      if (!conn?.isViewer) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, isViewer: false })
      return next
    }

    case "REKEY_CONNECTION": {
      const conn = state.get(action.fromKey)
      if (!conn) return state
      // Defensive: if toKey already has an entry, do not clobber it.
      if (state.has(action.toKey)) return state
      const next = new Map(state)
      next.delete(action.fromKey)
      next.set(action.toKey, { ...conn, contextKey: action.toKey })
      return next
    }

    case "STATUS_CHANGED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      const updated = { ...conn, status: action.status }
      if (action.status === "disconnected" || action.status === "error") {
        // Remote Control ran in the agent CLI, which is gone.
        updated.remoteControl = null
      }
      if (action.status === "prompting") {
        updated.hasPrompted = true
        updated.claudeApiRetry = null
        updated.error = null
        // Steering adoptions belong to the turn whose stream they split.
        updated.steeredMessageIds = EMPTY_STEERED_MESSAGE_IDS
        // Starting a prompt past an active AIR failure acknowledges it —
        // settle EVERYTHING (watermarks retained). A failure that is still
        // real re-arms via a higher revision on the same id.
        updated.sessionFailures = settleSessionFailures(
          conn.sessionFailures,
          "all"
        )
        // The predicted prompt was for this prompt's place, so it is spent
        // whatever the user sent (the backend clears its copy the same way).
        updated.promptSuggestion = null
      } else if (conn.status === "prompting") {
        // Prompt cycle ended: clear in-flight Claude API retry banner.
        updated.claudeApiRetry = null
        // AIR failures deliberately NOT settled here: leaving `prompting`
        // covers error/cancel exits too, where the incident did not recover —
        // settling on any exit painted a still-dead connection as a recovered
        // warning. The `turn_complete` handler settles warnings on a clean
        // `end_turn` instead (SETTLE_SESSION_FAILURES), after the response's
        // terminal error escalation (if any) has already landed.
      }
      next.set(action.contextKey, updated)
      return next
    }

    case "SET_BACKGROUND_OUTSTANDING": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const sameTasks = sameBackgroundTasks(conn.backgroundTasks, action.tasks)
      if (conn.backgroundOutstanding === action.outstanding && sameTasks) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        backgroundOutstanding: action.outstanding,
        // Kept by reference while unchanged, so the running list's memo holds.
        backgroundTasks: sameTasks ? conn.backgroundTasks : action.tasks,
      })
      return next
    }

    case "AGENTS_AT_WORK": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const same = sameAgentsAtWork(conn.agentsAtWork, action.agents)
      if (
        same &&
        conn.agentsMail === action.mail &&
        conn.agentsAsks === action.asks
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        agentsAtWork: same ? conn.agentsAtWork : action.agents,
        agentsMail: action.mail,
        agentsAsks: action.asks,
      })
      return next
    }

    case "TOOL_APPROVAL": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const merged = mergeToolApprovals(conn.toolApprovals, [action.approval])
      if (merged === conn.toolApprovals) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, toolApprovals: merged })
      return next
    }

    case "SET_ASK_DELEGATE": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        askDelegate: action.askDelegate,
      })
      return next
    }

    case "SESSION_STARTED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      // Mirrors the backend's `SessionStarted` arm: a CHANGED session id (a
      // fork) strands the AIR task rows, because their terminal frames are
      // published on the id this connection has left and never route here
      // again. The backend drops its table, and an empty snapshot table can't
      // clear ours for us (`mergeAsyncTasks` treats empty as "nothing to say"),
      // so without this the running list shows tasks that can never finish AND the
      // idle sweep below defers on them forever. Guarded on the id actually
      // changing, so a replayed announcement stays idempotent.
      const forked = conn.sessionId !== action.sessionId
      next.set(action.contextKey, {
        ...conn,
        sessionId: action.sessionId,
        asyncTasks: forked ? [] : conn.asyncTasks,
        // Likewise the predicted prompt: it follows the last turn of the
        // session left behind, and a fork starts from an earlier point of it.
        promptSuggestion: forked ? null : conn.promptSuggestion,
        // And Remote Control: codeg closes the session a fork leaves, and its
        // CLI with it.
        remoteControl: forked ? null : conn.remoteControl,
      })
      return next
    }

    case "SESSION_MODES": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if (sameModes(conn.modes, action.modes)) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        modes: action.modes,
      })
      return next
    }

    case "SESSION_CONFIG_OPTIONS": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const modes = modesFollowingModeOption(conn.modes, action.configOptions)
      // Kept as it is while the agent says the same, as when it only confirms
      // a pick that shows already.
      const configOptions = sameConfigOptions(
        conn.configOptions,
        action.configOptions
      )
        ? conn.configOptions
        : action.configOptions
      if (
        modes === conn.modes &&
        configOptions === conn.configOptions &&
        !conn.agentConfigOptions
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        modes,
        configOptions,
        agentConfigOptions: null,
      })
      return next
    }

    case "CONFIG_STALE_CHANGED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const kind = action.stale ? action.kind : null
      // A fresh stale=true is a NEW drift → un-dismiss so the banner reappears
      // even if the user had dismissed a previous one. stale=false clears it.
      const dismissed = action.stale ? false : conn.configStaleDismissed
      if (
        conn.configStale === action.stale &&
        conn.configStaleKind === kind &&
        conn.configStaleDismissed === dismissed
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        configStale: action.stale,
        configStaleKind: kind,
        configStaleDismissed: dismissed,
      })
      return next
    }

    case "DISMISS_CONFIG_STALE": {
      const conn = state.get(action.contextKey)
      if (!conn || conn.configStaleDismissed) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        configStaleDismissed: true,
      })
      return next
    }

    case "SELECTORS_READY": {
      const conn = state.get(action.contextKey)
      if (!conn || conn.selectorsReady) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        selectorsReady: true,
      })
      return next
    }

    case "PROMPT_CAPABILITIES": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if (
        samePromptCapabilities(
          conn.promptCapabilities,
          action.promptCapabilities
        )
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        promptCapabilities: action.promptCapabilities,
      })
      return next
    }

    case "FORK_SUPPORTED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if (conn.supportsFork === action.supported) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        supportsFork: action.supported,
      })
      return next
    }

    case "REWIND_SUPPORTED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if (
        conn.supportsRewind === action.supported &&
        conn.rewindsFiles === action.files
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        supportsRewind: action.supported,
        rewindsFiles: action.files,
      })
      return next
    }

    case "COMPOSER_MODE_CHANGED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if ((conn.composerModeId ?? null) === action.modeId) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, composerModeId: action.modeId })
      return next
    }

    case "SELECTORS_LOCKED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      if ((conn.selectorsLocked ?? false) === action.locked) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, selectorsLocked: action.locked })
      return next
    }

    case "MODE_CHANGED": {
      const conn = state.get(action.contextKey)
      if (!conn?.modes) return state
      const configOptions = conn.configOptions
        ? modeOptionsPointedAt(conn.configOptions, action.modeId)
        : conn.configOptions
      const agentConfigOptions = conn.agentConfigOptions
        ? modeOptionsPointedAt(conn.agentConfigOptions, action.modeId)
        : conn.agentConfigOptions
      if (
        conn.modes.current_mode_id === action.modeId &&
        configOptions === conn.configOptions &&
        agentConfigOptions === conn.agentConfigOptions
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        modes: {
          ...conn.modes,
          current_mode_id: action.modeId,
        },
        configOptions,
        agentConfigOptions,
      })
      return next
    }

    case "CONFIG_OPTION_CHANGED": {
      const conn = state.get(action.contextKey)
      if (!conn?.configOptions) return state
      const options = conn.configOptions
      const idx = options.findIndex((o) => o.id === action.configId)
      if (idx === -1) return state
      const opt = options[idx]
      const kind = nextConfigOptionKind(opt.kind, action.valueId)
      if (!kind) return state
      const updated = [...options]
      updated[idx] = { ...opt, kind }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        configOptions: updated,
        agentConfigOptions: conn.agentConfigOptions ?? options,
      })
      return next
    }

    case "CONFIG_OPTIONS_RESTORED": {
      const conn = state.get(action.contextKey)
      if (!conn?.agentConfigOptions) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        configOptions: conn.agentConfigOptions,
        agentConfigOptions: null,
      })
      return next
    }

    case "STEERING_MESSAGE": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      // Only a running turn takes a mid-turn message; out of turn the note
      // keeps its strip (it is absent from `steeredMessageIds`). The message
      // itself reaches the transcript as an item.
      if (conn.status !== "prompting") return state
      // Idempotent by note id: the submit broadcast reaches every attached
      // client, and one client is also the sender.
      if (conn.steeredMessageIds.includes(action.id)) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        steeredMessageIds: [...conn.steeredMessageIds, action.id],
      })
      return next
    }

    case "TURN_FAILED": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      // Only a running turn fails; the line itself reaches the transcript as
      // the turn's failure.
      if (conn.status !== "prompting") return state
      const message = action.message.trim()
      if (!message) return state
      // Idempotent, so a reducer run twice notes it once.
      noteTurnFailure(
        message,
        action.limit === true,
        action.failedAt ?? Date.now()
      )
      return state
    }

    case "CLAUDE_API_RETRY": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        claudeApiRetry: action.retry,
      })
      return next
    }

    case "SESSION_FAILURE": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const merged = upsertSessionFailure(conn.sessionFailures, action.record)
      // Stale/replayed upserts are rejected by reference — no re-render.
      if (merged === conn.sessionFailures) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, sessionFailures: merged })
      return next
    }

    case "ASYNC_TASK": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const merged = upsertAsyncTask(conn.asyncTasks, action.delta)
      // A delta for a task we never saw announced changes nothing — same
      // reference, no re-render.
      if (merged === conn.asyncTasks) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, asyncTasks: merged })
      return next
    }

    case "SETTLE_SESSION_FAILURES": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const settled = settleSessionFailures(conn.sessionFailures, action.scope)
      // Nothing needed settling — same reference, no re-render.
      if (settled === conn.sessionFailures) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, sessionFailures: settled })
      return next
    }

    case "DISMISS_SESSION_FAILURES": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const dismissed = dismissSessionFailures(conn.sessionFailures, action.ids)
      // Unknown ids / already resolved — same reference, no re-render.
      if (dismissed === conn.sessionFailures) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, sessionFailures: dismissed })
      return next
    }

    case "ERROR": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        claudeApiRetry: null,
        error: action.message,
        errorLevel: action.level,
        errorCode: action.code ?? null,
      })
      return next
    }

    case "ACP_LOAD_ERROR": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        loadError: action.message,
        loadErrorCommand: action.command ?? null,
      })
      return next
    }

    case "CLEAR_ACP_LOAD_ERROR": {
      const conn = state.get(action.contextKey)
      if (!conn || (conn.loadError === null && conn.loadErrorCommand === null))
        return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        loadError: null,
        loadErrorCommand: null,
      })
      return next
    }

    case "AVAILABLE_COMMANDS": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const commands = dedupeCommandsByName(action.commands)
      if (sameCommands(conn.availableCommands, commands)) return state
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        availableCommands: commands,
      })
      return next
    }

    case "USAGE_UPDATE": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      // Ignore usage updates that reset used to 0 when we already have
      // valid data — these come from synthetic responses for local commands
      // like /context and would overwrite the real context window usage.
      if (action.usage.used === 0 && conn.usage && conn.usage.used > 0) {
        return state
      }
      if (
        conn.usage?.used === action.usage.used &&
        conn.usage?.size === action.usage.size
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, {
        ...conn,
        usage: action.usage,
      })
      return next
    }

    case "PROMPT_SUGGESTION": {
      const conn = state.get(action.contextKey)
      if (!conn || conn.promptSuggestion === action.text) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, promptSuggestion: action.text })
      return next
    }

    case "USAGE_LIMITS_REPORT": {
      const conn = state.get(action.contextKey)
      if (!conn || conn.usageReportId === action.reportId) return state
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, usageReportId: action.reportId })
      return next
    }

    case "REMOTE_CONTROL": {
      const conn = state.get(action.contextKey)
      if (!conn) return state
      const before = conn.remoteControl
      const after = action.remoteControl
      if (
        (before === null && after === null) ||
        (before !== null &&
          after !== null &&
          before.session_url === after.session_url &&
          !before.at_startup === !after.at_startup)
      ) {
        return state
      }
      const next = new Map(state)
      next.set(action.contextKey, { ...conn, remoteControl: after })
      return next
    }

    default:
      return state
  }
}

// ── Helper: extract affected key from action ──

export function getAffectedKey(action: Action): string | null {
  if (action.type === "REMOVE_ALL") return null // special: all keys
  if ("contextKey" in action) return action.contextKey
  return null
}
