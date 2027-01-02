"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { sourceArgument } from "@/contexts/acp/connection"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { useTaskContext } from "@/contexts/task-context"
import { useConnection, type UseConnectionReturn } from "@/hooks/use-connection"
import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import { notify } from "@/lib/notify"
import { parseSourceError } from "@/lib/source-error"
import {
  isConnectionBusy,
  isConnectionGoneError,
  type ConnectionWork,
} from "@/lib/connection-teardown"
import { TurnBusyError } from "@/lib/turn-busy"
import { ConnectionReplacedError } from "@/lib/connection-replaced"
import { ConversationMovedError } from "@/lib/conversation-moved"
import { RewindRefusedError } from "@/lib/rewind-refused"
import {
  AlreadyContinuedError,
  heldPromptOf,
  PromptDeniedError,
  type HeldPrompt,
} from "@/lib/extensions/acp-compat"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import type { PickTaken } from "@/contexts/acp/actions-context"
import type { PromptRewindTarget, PromptSendWatch } from "@/lib/api"
import { DeliveryUnknownError, isAnswerLost } from "@/lib/prompt-delivery"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  agentOfNextMessage,
  refreshConversationSource,
} from "@/stores/conversation-source-store"
import { refreshSources } from "@/stores/sources-store"
import { deliveryOnRecord, stopSending } from "@/stores/unsent-prompts-store"
import {
  type AgentType,
  type PromptDraft,
  type PromptHandle,
} from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"

interface UseConnectionLifecycleOptions {
  contextKey: string
  agentType: AgentType
  /**
   * The source picked by hand for a draft; `undefined` to have one picked by
   * the rules. A conversation with a row always runs on the one its row names,
   * so it matters only until then.
   */
  agentInstance?: AgentInstanceId
  isActive: boolean
  /** Continue a queued first send while hidden, without taking activeKey. */
  autoConnect?: boolean
  workingDir?: string
  sessionId?: string
  /**
   * Persisted conversation id (when known). Passed to `connect()` so it can
   * discover and attach to a live connection another client already owns
   * (cross-client viewing) instead of always spawning a fresh agent.
   */
  conversationId?: number
  /**
   * True while the CALLER is deliberately holding auto-connect back until it
   * has resolved something the connection needs — today a historical
   * conversation's `external_id`, which must be known before connecting or the
   * backend falls back to `session/new` and orphans the history.
   *
   * It exists because `isActive` cannot say this: callers pass
   * `isActive && canConnectYet`, which collapses "this tab is in the
   * background" (nothing should happen) with "this tab is opening and is
   * waiting on its own fetch" (something IS happening, it just has nothing to
   * show yet). Without the distinction that wait — the first, silent leg of
   * opening an old conversation — produced no loading state and no status-bar
   * task, so the window read as a dead composer.
   *
   * Callers should AND it with their own active flag: a background tab must not
   * put a row in the (global) status bar.
   */
  preparing?: boolean
  /**
   * The agent asks whether it may open the folder, before it opens its
   * session: that waits for the user, so the status bar has no session coming
   * up to tell of.
   */
  asksTrust?: boolean
  /**
   * Read at unmount-cleanup time: true when the component is unmounting
   * because the view is being REPARENTED (its tab moved between split groups /
   * an unsplit merged it), not closed. A transient unmount must not
   * disconnect — the remounted instance re-attaches to the same live
   * connection under the same contextKey.
   */
  isTransientUnmount?: () => boolean
}

export interface UseConnectionLifecycleReturn {
  conn: UseConnectionReturn
  /** A session is on its way that will say what the agent can be set to. */
  selectorsPending: boolean
  /** One is there, but isn't ready to be sent to. */
  selectorsLoading: boolean
  autoConnectError: string | null
  handleFocus: () => void
  handleSend: (
    draft: PromptDraft,
    modeId?: string | null,
    opts?: {
      folderId?: number | null
      conversationId?: number | null
      clientMessageId?: string | null
      /** An edited message's rewind, done with the send (`acpPrompt`). */
      rewind?: PromptRewindTarget | null
      /**
       * Called instead of the error toast when the agent declined the
       * `rewind`: nothing changed and nothing was sent.
       */
      onRewindRefused?: (refusal: RewindRefusedError) => void
      /**
       * Called when the message certainly wasn't sent, as the connection it was
       * for is gone: removed by a reconnect while the send waited for a setter,
       * ended on the backend, or left by its conversation. It can go out once
       * the conversation is open again. Not for a `rewind`, which fails.
       */
      onNotSent?: () => void
      /** Called when the message went out. */
      onAdmitted?: () => void
      /**
       * Called when the backend rejected the send because a turn was already
       * in flight (a second, concurrent prompt). The caller re-queues the
       * draft instead of treating it as an error.
       */
      onTurnInProgress?: () => void
      /**
       * Called for every OTHER send failure (413, hydration failure, network
       * drop) after the error toast is shown. The caller must settle any
       * optimistic state it created for this send — roll back the optimistic
       * user turn so the conversation doesn't stay `awaiting_persist` (which
       * would block queue auto-flush) and doesn't display the failed prompt
       * as though it were sent. The draft is deliberately NOT re-queued: a
       * deterministic failure would otherwise retry forever.
       */
      onSendFailed?: (error: unknown) => void
      /** The caller shows such a failure itself (the composer's "not sent"
       *  list), so no toast is raised for it. */
      showsSendFailure?: boolean
      /** Called right before the prompt goes to the backend: a failure before
       *  that means it certainly never left. */
      onDispatch?: () => void
      watch?: PromptSendWatch
      /** Send this held prompt's handle instead of `draft` (a queued row an
       *  extension already admitted; plan §7.3). */
      promptHandle?: PromptHandle | null
      /**
       * Called instead of `onTurnInProgress` when the backend admitted the
       * prompt but a turn was in flight, and holds it for a later send: the
       * caller queues the handle and its approved display copy rather than
       * the draft. Without it the rejection takes the busy path as before.
       */
      onRerouted?: (held: HeldPrompt) => void
      /**
       * Called instead of the error toast when an extension refused the
       * prompt: nothing changed, the caller gives the draft back and says why.
       */
      onPromptDenied?: (error: PromptDeniedError) => void
      /** The message continues a turn that Codeg's closing cut off: it goes
       *  out only if nobody has continued it yet. */
      continuesCutOff?: boolean
      /** Called when somebody had: nothing was sent, and it is no error. */
      onAlreadyContinued?: () => void
    }
  ) => Promise<void>
  /** `saveAsDefault`: the pick also becomes the new-conversation default —
   *  only for an explicit pick in a draft (codeg#1179). Resolves to `false`
   *  when no connection of this agent was there to take it. */
  handleSetConfigOption: (
    configId: string,
    valueId: string,
    opts?: { saveAsDefault?: boolean }
  ) => Promise<PickTaken>
  handleCancel: () => void
  /**
   * A prompt this surface sent is still being admitted — the extensions'
   * `prompt.before` hooks run before the agent's turn starts, so the
   * connection does not read `prompting` yet — and a stop would take it back
   * (`handleCancel` voids it: the backend answers `cancelled`). The composer
   * offers its stop button meanwhile.
   */
  admitting: boolean
}

/**
 * Unmount-cleanup decision: disconnect unless this client OWNS a connection
 * that still has work in flight — a prompting turn, launched-but-unresolved
 * background tasks (async sub-agents / background shells, on either the
 * watcher's count or the AIR task table), Remote Control, or agents it
 * started that have work left. Disconnecting an
 * owner kills the agent CLI, and that work with it; busy owners are left to
 * the idle sweeps, which exempt them until the work settles (or the backend
 * max-age valve expires it). Viewers always tear down: their disconnect only
 * detaches (never kills the owner's agent), and the sweep skips viewers so
 * leaving one attached would leak its subscription.
 * EXCEPT on a transient unmount (tab reparented across split groups, not
 * closed): the remounted view re-attaches to the same connection, so neither
 * owners nor viewers tear down.
 * Shares `isConnectionBusy` with the preview-replacement release
 * (`disconnectIfIdle`) and the sweeps so the teardown paths can't drift apart.
 * Exported for tests.
 */
export function shouldDisconnectOnUnmount(
  args: ConnectionWork & {
    isViewer: boolean
    transientUnmount?: boolean
  }
): boolean {
  if (args.transientUnmount) return false
  if (args.isViewer) return true
  return !isConnectionBusy(args)
}

function isExpectedConnectError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false
  if (parseSourceError(error)) return true
  return (error as { alerted?: unknown }).alerted === true
}

/**
 * Whether a connect or a message was refused for what the conversation runs
 * on. The composer says so by what the sources say, not by the error, so they
 * are read again.
 */
function refusedForSource(
  error: unknown,
  agentType: AgentType,
  conversationId: number | undefined
): boolean {
  const refused = parseSourceError(error)
  if (!refused) return false
  // It may have been about the agent the message was to go to.
  const to = refused.code === "source_not_switched" ? refused.to : undefined
  void refreshSources((to && parseAgentInstanceId(to)?.kind) || agentType)
  if (conversationId !== undefined) {
    void refreshConversationSource(conversationId)
  }
  return true
}

/**
 * Whether a message arrived whose sending was stopped before there was an
 * answer. One that didn't is given back, like one that is stopped while the
 * backend admits it.
 */
async function arrivedBeforeStop(
  opId: string,
  failure: unknown
): Promise<true> {
  const known = await deliveryOnRecord(opId)
  if (known === "sent") return true
  if (known === "not_sent") {
    throw new PromptDeniedError({ reason: "", cancelled: true })
  }
  throw known === "unknown" ? new DeliveryUnknownError() : failure
}

export function useConnectionLifecycle({
  contextKey,
  agentType,
  agentInstance,
  isActive,
  autoConnect = isActive,
  workingDir,
  sessionId,
  conversationId,
  preparing = false,
  asksTrust = false,
  isTransientUnmount,
}: UseConnectionLifecycleOptions): UseConnectionLifecycleReturn {
  const t = useTranslations("Folder.chat.connectionLifecycle")
  const { setActiveKey, releaseActiveKey, touchActivity } = useAcpActions()
  const { addTask, updateTask, removeTask } = useTaskContext()
  const conn = useConnection(contextKey)

  // Destructure stable callbacks (depend only on actions + contextKey)
  // vs. volatile derived state (status, modes, etc.)
  const {
    status,
    selectorsReady,
    connect: connConnect,
    disconnect: connDisconnect,
    sendPrompt,
    setMode: connSetMode,
    setConfigOption: connSetConfigOption,
    cancel: connCancel,
    modes,
    configOptions,
  } = conn
  const isInteractiveStatus = status === "connected" || status === "prompting"
  const hasSelectorsData = modes !== null || configOptions !== null
  const effectiveSelectorsReady = selectorsReady || hasSelectorsData
  const selectorTaskIdRef = useRef<string | null>(null)
  // Visual only: whether the selector chips are worth waiting for.
  // `preparing` is the leg BEFORE `connecting`, when the caller is still
  // resolving what to connect to; the selectors are just as unknown there, and
  // leaving it out is what made an opening conversation show a bare composer.
  const selectorsPending =
    preparing ||
    status === "connecting" ||
    (isInteractiveStatus && !effectiveSelectorsReady)
  // Gate for send button: block until the backend session is fully
  // initialized (selectorsReady from the real backend event, not cache).
  const selectorsLoading = isInteractiveStatus && !selectorsReady
  const [lastAutoConnectError, setLastAutoConnectError] = useState<{
    contextKey: string
    agentType: AgentType
    agentInstance: AgentInstanceId | undefined
    message: string
  } | null>(null)

  // A conversation with a row runs on what the row names, and its connection
  // goes along when that is another agent: only a draft connects anew for the
  // one selected.
  const hasRow = conversationId !== undefined && conversationId > 0
  const [connectFor, setConnectFor] = useState({ agentType, agentInstance })
  if (
    !hasRow &&
    (connectFor.agentType !== agentType ||
      connectFor.agentInstance !== agentInstance)
  ) {
    setConnectFor({ agentType, agentInstance })
  }

  // Refs for auto-connect effect, which intentionally avoids volatile
  // dependencies to prevent reconnect loops. Synced via useEffect —
  // effects run in declaration order, so these are current before
  // the auto-connect effect reads them.
  const statusRef = useRef(status)
  useEffect(() => {
    statusRef.current = status
  }, [status])
  const isViewerRef = useRef(conn.isViewer)
  useEffect(() => {
    isViewerRef.current = conn.isViewer
  }, [conn.isViewer])
  // The rest of what the unmount teardown gate weighs, kept whole: the gate's
  // type names every kind of work, so one can't be dropped on the way here.
  const {
    backgroundOutstanding,
    asyncTasks,
    remoteControl,
    agentsAtWork,
    agentsMail,
  } = conn
  const liveWorkRef = useRef({
    backgroundOutstanding,
    asyncTasks,
    remoteControl,
    agentsAtWork,
    agentsMail,
  })
  useEffect(() => {
    liveWorkRef.current = {
      backgroundOutstanding,
      asyncTasks,
      remoteControl,
      agentsAtWork,
      agentsMail,
    }
  }, [
    backgroundOutstanding,
    asyncTasks,
    remoteControl,
    agentsAtWork,
    agentsMail,
  ])
  const contextKeyRef = useRef(contextKey)
  useEffect(() => {
    contextKeyRef.current = contextKey
  }, [contextKey])
  const connConnectRef = useRef(connConnect)
  useEffect(() => {
    connConnectRef.current = connConnect
  }, [connConnect])
  const sessionIdRef = useRef(sessionId)
  useEffect(() => {
    sessionIdRef.current = sessionId
  }, [sessionId])
  const conversationIdRef = useRef(conversationId)
  useEffect(() => {
    conversationIdRef.current = conversationId
  }, [conversationId])
  const agentRef = useRef({ agentType, agentInstance })
  useEffect(() => {
    agentRef.current = { agentType, agentInstance }
  }, [agentType, agentInstance])
  const modeIdRef = useRef<string | null>(modes?.current_mode_id ?? null)
  useEffect(() => {
    modeIdRef.current = modes?.current_mode_id ?? null
  }, [modes?.current_mode_id])
  // Sync activeKey when this view is the active tab
  useEffect(() => {
    if (isActive && contextKey) {
      setActiveKey(contextKey)
      touchActivity(contextKey)
    }
  }, [isActive, contextKey, setActiveKey, touchActivity])

  // Auto-connect when tab becomes active and workingDir is available.
  // Depends on autoConnect + workingDir + connectFor so that connections wait
  // for folder info to load (workingDir transitions from undefined →
  // folder.path), and so that changing folders, or a draft's agent or source,
  // on an already-connected tab triggers a reconnect. The context's connect()
  // dedups same-param calls and disconnects+reconnects when workingDir, or a
  // draft's agentType or source, differs. Status changes must NOT re-trigger
  // this to avoid infinite reconnect loops on transient errors.
  useEffect(() => {
    if (!autoConnect) return
    if (!workingDir) return
    const { agentType, agentInstance } = agentRef.current
    let cancelled = false
    connConnectRef
      .current(
        agentType,
        workingDir,
        sessionIdRef.current,
        conversationIdRef.current,
        ...sourceArgument(agentInstance)
      )
      .then(() => {
        if (!cancelled) {
          setLastAutoConnectError(null)
        }
      })
      .catch((e: unknown) => {
        const refused = refusedForSource(
          e,
          agentType,
          conversationIdRef.current
        )
        if (!cancelled && !refused) {
          setLastAutoConnectError({
            contextKey: contextKeyRef.current,
            agentType,
            agentInstance,
            message: toErrorMessage(e),
          })
        }
        if (!isExpectedConnectError(e)) {
          console.error("[ConnLifecycle] auto-connect:", e)
        }
      })
    return () => {
      cancelled = true
    }
  }, [autoConnect, workingDir, connectFor])

  // Status-bar task for the two legs that precede a usable session:
  //   "preparing"  — the caller is resolving what to connect to (see `preparing`)
  //   "connecting" — `connect()` is in flight: agent spawn, ACP `initialize`,
  //                  then `session/resume|load|new`
  // (The third leg, session init after `connected`, has its own task below.)
  // A task's label is fixed when it is added, so a change to what it names
  // retires the old row and mints a new one rather than leaving stale wording
  // on screen. That is the leg, and also the agent: a draft can switch agents
  // while it connects, and the status reads `connecting` straight through it.
  // The agent named is the one actually coming up — the entry's own while one
  // is there (the switch has yet to tear it down, or a failed preflight left
  // it running), else the one asked for.
  const connAgentType = conn.agentType
  const taskIdRef = useRef<string | null>(null)
  const taskLabelKeyRef = useRef<string | null>(null)
  useEffect(() => {
    const phase =
      status === "connecting" ? "connecting" : preparing ? "preparing" : null
    const taskAgentType = connAgentType ?? agentType
    const labelKey = phase === null ? null : `${phase}:${taskAgentType}`
    if (labelKey !== null && labelKey === taskLabelKeyRef.current) return
    taskLabelKeyRef.current = labelKey
    if (taskIdRef.current) {
      const finished = taskIdRef.current
      taskIdRef.current = null
      if (
        phase === null &&
        (status === "connected" || status === "prompting")
      ) {
        updateTask(finished, { status: "completed" })
      } else if (phase === null && status === "error") {
        updateTask(finished, {
          status: "failed",
          error: t("errors.connectionFailed"),
        })
      } else {
        removeTask(finished)
      }
    }
    if (phase === null) return
    // The agent is in the id too: a switch can retire a row and mint its
    // replacement within the same millisecond.
    const id = `acp-${phase}-${taskAgentType}-${Date.now()}`
    taskIdRef.current = id
    const agent = getAgentLabel(taskAgentType)
    addTask(
      id,
      phase === "connecting"
        ? t("tasks.connectingTitle", { agent })
        : t("tasks.preparingTitle", { agent }),
      phase === "connecting"
        ? t("tasks.connectingDescription")
        : t("tasks.preparingDescription")
    )
    updateTask(id, { status: "running" })
  }, [
    status,
    preparing,
    addTask,
    updateTask,
    removeTask,
    agentType,
    connAgentType,
    t,
  ])

  const clearSelectorTask = useCallback(() => {
    if (selectorTaskIdRef.current) {
      removeTask(selectorTaskIdRef.current)
      selectorTaskIdRef.current = null
    }
  }, [removeTask])

  useEffect(() => {
    const isInteractive = status === "connected" || status === "prompting"
    if (!isInteractive) {
      clearSelectorTask()
      return
    }

    if (selectorsReady || asksTrust) {
      clearSelectorTask()
      return
    }

    if (!selectorTaskIdRef.current) {
      const id = `acp-session-init-${Date.now()}`
      selectorTaskIdRef.current = id
      const agent = getAgentLabel(connAgentType ?? agentType)
      addTask(
        id,
        t("tasks.initSessionTitle", { agent }),
        t("tasks.initSessionDescription")
      )
      updateTask(id, { status: "running" })
    }
  }, [
    status,
    selectorsReady,
    asksTrust,
    agentType,
    connAgentType,
    addTask,
    updateTask,
    clearSelectorTask,
    t,
  ])

  // Keep a ref to disconnect so the unmount cleanup always calls the
  // latest version without adding it as a dependency.
  const connDisconnectRef = useRef(connDisconnect)
  useEffect(() => {
    connDisconnectRef.current = connDisconnect
  }, [connDisconnect])
  const releaseActiveKeyRef = useRef(releaseActiveKey)
  useEffect(() => {
    releaseActiveKeyRef.current = releaseActiveKey
  }, [releaseActiveKey])
  const isTransientUnmountRef = useRef(isTransientUnmount)
  useEffect(() => {
    isTransientUnmountRef.current = isTransientUnmount
  }, [isTransientUnmount])

  // Clean up on unmount (e.g. tab closed): disconnect the ACP connection
  // so it doesn't leak, and remove lingering tasks.
  // However, if the agent is actively prompting (generating a response),
  // keep it alive so it can finish in the background — the idle sweep
  // will clean it up once it transitions back to "connected".
  useEffect(() => {
    return () => {
      const transientUnmount = isTransientUnmountRef.current?.() === true
      // Owners keep a prompting agent alive in the background to finish the
      // turn (the idle sweep reclaims it once it returns to "connected"), and
      // likewise while background work is still live (async sub-agents /
      // background shells / monitors, Remote Control, the agents it
      // started) — disconnecting kills the agent CLI and that work with
      // it. Both sweeps already exempt such connections; once the work
      // settles (or the max-age valve expires it) the normal idle sweep
      // reclaims the connection.
      // Viewers are different: disconnect() only DETACHES them (it never
      // acpDisconnects — that belongs to the owner), so tearing a viewer down
      // mid-turn is safe and leaves the owner's agent untouched. And it's
      // necessary: the idle sweep skips viewers, so a viewer left attached
      // here would leak its WS subscription until the whole provider unmounts.
      if (
        shouldDisconnectOnUnmount({
          ...liveWorkRef.current,
          status: statusRef.current,
          isViewer: isViewerRef.current,
          transientUnmount,
        })
      ) {
        connDisconnectRef.current(true).catch(() => {})
      }
      // The active key names the view on screen, and this one is gone. Left
      // claimed, it would hold the busy owner kept running above out of both
      // sweeps for good: the keepalive touches the active key and the idle
      // sweep skips it. Not on a transient unmount — the remounted view claims
      // the same key, and a release that landed after its claim would undo it.
      if (!transientUnmount) releaseActiveKeyRef.current(contextKeyRef.current)
      // Task cleanup stays unconditional even on transient unmounts — the
      // remounted instance mints fresh task ids, so stale ones would orphan.
      if (taskIdRef.current) {
        removeTask(taskIdRef.current)
      }
      clearSelectorTask()
    }
  }, [removeTask, clearSelectorTask])

  const handleFocus = useCallback(() => {
    // Respect the caller's readiness gate — e.g. historical conversations
    // set isActive=false until the session's external_id resolves, to
    // avoid connecting with sessionId=undefined and orphaning context.
    if (!isActive) return
    touchActivity(contextKey)
    if (!status || status === "disconnected" || status === "error") {
      setLastAutoConnectError(null)
      connConnect(
        agentType,
        workingDir,
        sessionId,
        conversationId,
        ...sourceArgument(agentInstance)
      ).catch((e: unknown) => {
        refusedForSource(e, agentType, conversationId)
        if (!isExpectedConnectError(e)) {
          console.error("[ConnLifecycle] connect:", e)
        }
      })
    }
  }, [
    isActive,
    agentType,
    agentInstance,
    workingDir,
    sessionId,
    conversationId,
    status,
    connConnect,
    contextKey,
    touchActivity,
  ])

  // Why connecting failed, for the composer's inline banner. The auto-connect's
  // own rejection says it first; a request parked behind another in-flight
  // connect never rejects to it (its promise resolves at once, and the run
  // that fails comes later), so fall back to what the provider published for
  // this key — the record the toast and the status chip show — as long as it
  // names the agent this surface wants, which only a draft chooses. `detail ??
  // title` is the text that request would have rejected with. Last, an agent
  // that started but quit before its session came up: no `connect()` failed,
  // and the reason is on the entry it left behind.
  const isAsked = (agent: AgentType) => hasRow || agent === agentType
  const { connectError } = conn
  const publishedConnectError =
    connectError && isAsked(connectError.agentType) ? connectError : null
  const startError =
    (status === "disconnected" || status === "error") &&
    connAgentType !== null &&
    isAsked(connAgentType) &&
    !selectorsReady
      ? conn.error
      : null
  const autoConnectError =
    status === "connected" || status === "prompting"
      ? null
      : lastAutoConnectError?.contextKey === contextKey &&
          isAsked(lastAutoConnectError.agentType) &&
          (hasRow || lastAutoConnectError.agentInstance === agentInstance)
        ? lastAutoConnectError.message
        : publishedConnectError
          ? (publishedConnectError.detail ?? publishedConnectError.title)
          : (startError ?? null)

  // How many of this surface's sends went to the backend and are still
  // waiting for its answer (`acp_prompt` returns once the prompt is admitted
  // and sent, or refused). Counted rather than flagged: a second send can
  // overlap the first's answer.
  const [sendsInFlight, setSendsInFlight] = useState(0)
  const admitting = sendsInFlight > 0 && status === "connected"

  // sendPrompt and connCancel are stable (depend only on actions +
  // contextKey), so these callbacks are effectively stable.
  const handleSend = useCallback(
    (
      draft: PromptDraft,
      modeId?: string | null,
      opts?: {
        folderId?: number | null
        conversationId?: number | null
        clientMessageId?: string | null
        rewind?: PromptRewindTarget | null
        onRewindRefused?: (refusal: RewindRefusedError) => void
        onNotSent?: () => void
        onAdmitted?: () => void
        onTurnInProgress?: () => void
        onSendFailed?: (error: unknown) => void
        showsSendFailure?: boolean
        onDispatch?: () => void
        watch?: PromptSendWatch
        promptHandle?: PromptHandle | null
        onRerouted?: (held: HeldPrompt) => void
        onPromptDenied?: (error: PromptDeniedError) => void
        continuesCutOff?: boolean
        onAlreadyContinued?: () => void
      }
    ) => {
      touchActivity(contextKey)
      const onTurnInProgress = opts?.onTurnInProgress
      const onSendFailed = opts?.onSendFailed
      // Counted from when the prompt goes to the backend, not while it waits
      // for a mode or option change: a stop before then would not reach it.
      let dispatched = false
      const isOver = () => opts?.watch?.isOver?.() ?? false
      const onDispatch = () => {
        // Its conversation was closed before it could go.
        if (isOver()) throw new DOMException("Not waited for", "AbortError")
        dispatched = true
        opts?.onDispatch?.()
        setSendsInFlight((count) => count + 1)
      }
      let olderServer = false
      const watch: PromptSendWatch = {
        ...opts?.watch,
        onNoRecord: () => {
          olderServer = true
          opts?.watch?.onNoRecord?.()
        },
      }
      // Returned (handled: it never rejects) so a draft's first send can hold
      // its selector lock until the prompt was acknowledged or failed.
      return (async () => {
        try {
          // An edited message stays with the session it is edited in, and so
          // does one that goes on with a turn.
          const stays = Boolean(opts?.rewind) || opts?.continuesCutOff === true
          const id = opts?.conversationId ?? conversationIdRef.current
          const picked = !stays && id ? agentOfNextMessage(id) : null
          const goesTo = picked instanceof Promise ? await picked : picked
          const currentModeId = modeIdRef.current
          // Another agent begins in what was picked with it (`SwitchStart`).
          if (goesTo === null && modeId && modeId !== currentModeId) {
            await connSetMode(modeId)
            // Optimistically track selected mode to avoid duplicate set_mode
            // calls before CurrentModeUpdate arrives from the agent.
            modeIdRef.current = modeId
          }
          const send = {
            ...opts,
            onDispatch,
            watch,
            ...(goesTo ? { goesTo, workingDir } : {}),
          }
          let went: boolean
          try {
            went = await sendPrompt(draft.blocks, send)
          } catch (failure) {
            const opId = opts?.clientMessageId
            const stopped = opts?.watch?.signal?.aborted && !isOver()
            if (!stopped || !opId || !isAnswerLost(failure)) throw failure
            went = await arrivedBeforeStop(opId, failure)
          }
          if (isOver()) return
          if (went) opts?.onAdmitted?.()
          else opts?.onNotSent?.()
        } finally {
          // Answered (sent, held, refused or failed): no longer admitting.
          if (dispatched) setSendsInFlight((count) => Math.max(0, count - 1))
        }
      })().catch((failure: unknown) => {
        if (isOver()) return
        const connectionLeft =
          failure instanceof ConnectionReplacedError ||
          isConnectionGoneError(failure)
        // Only a server that knows a message by its id is sent one again.
        const sendsAgain = !olderServer && !opts?.rewind
        if (connectionLeft && sendsAgain && opts?.onNotSent) {
          opts.onNotSent()
          return
        }
        // Where the conversation went on, nothing is connected any more.
        const e =
          failure instanceof ConnectionReplacedError
            ? new Error(t("errors.connectionFailed"))
            : failure
        if (e instanceof RewindRefusedError && opts?.onRewindRefused) {
          opts.onRewindRefused(e)
          return
        }
        // Admitted, then held for later because a turn was in flight: queue
        // the held prompt. Ahead of the busy check, as the rejection IS the
        // busy one for a caller that does not take held prompts.
        const held = heldPromptOf(e)
        if (held && opts?.onRerouted) {
          opts.onRerouted(held)
          return
        }
        if (e instanceof PromptDeniedError && opts?.onPromptDenied) {
          opts.onPromptDenied(e)
          return
        }
        if (e instanceof AlreadyContinuedError) {
          opts?.onAlreadyContinued?.()
          return
        }
        if (e instanceof TurnBusyError) {
          // A turn was already in flight on the connection (another
          // co-controlling client, or a "prompting" status this client hadn't
          // observed yet). Not an error — the draft is re-queued by the caller
          // so it auto-sends when the current turn finishes.
          onTurnInProgress?.()
          return
        }
        if (e instanceof ConversationMovedError) {
          // The conversation was moved to another project and this connection
          // still runs in the folder it left. Say where it went and pull the
          // rows: the tab follows its row to the new folder, which reconnects
          // the agent there. The message is not resent on its own — the user
          // sends it again from the new folder.
          const folder =
            e.folderId != null
              ? useAppWorkspaceStore.getState().getFolder(e.folderId)
              : undefined
          notify({
            level: "warning",
            key: `conversation-moved:${contextKey}`,
            title: t("errors.conversationMoved", {
              folder: folder?.alias || folder?.name || "",
            }),
          })
          void useAppWorkspaceStore.getState().refreshConversations()
          onSendFailed?.(e)
          return
        }
        if (refusedForSource(e, agentType, conversationIdRef.current)) {
          onSendFailed?.(e)
          return
        }
        console.error("[ConnLifecycle] sendPrompt:", e)
        // The composer already cleared itself (sends are fire-and-forget), so
        // without a toast a failed send — an oversized body 413'd by the
        // server, a hydration failure, a network drop — looks like the message
        // simply vanished. Surface the failure; prefer the structured backend
        // message over a bare stringification.
        // A caller that shows it itself, with the message, needs no toast.
        if (!opts?.showsSendFailure) {
          const appError = extractAppCommandError(e)
          const message =
            appError?.message ??
            (e instanceof Error ? e.message : String(e ?? "unknown error"))
          notify({
            level: "error",
            key: `send-failed:${contextKey}`,
            title: t("errors.sendPromptFailed", { error: message }),
          })
        }
        // Let the caller settle its optimistic state (roll back the phantom
        // user turn, drop out of awaiting_persist so the queue keeps
        // flushing). Runs after the toast so the state rollback can't hide
        // the failure.
        onSendFailed?.(e)
      })
    },
    [
      agentType,
      connSetMode,
      sendPrompt,
      contextKey,
      touchActivity,
      t,
      workingDir,
    ]
  )

  const handleCancel = useCallback(() => {
    connCancel().catch((e: unknown) =>
      console.error("[ConnLifecycle] cancel:", e)
    )
    const id = conversationIdRef.current
    if (id !== undefined) stopSending(id)
  }, [connCancel])

  const handleSetConfigOption = useCallback(
    (configId: string, valueId: string, opts?: { saveAsDefault?: boolean }) => {
      // The connection here still belongs to another agent (a draft mid-switch,
      // or one whose new pick could not connect), so the options on screen are
      // the selected agent's remembered ones. Applying the edit would hand the
      // other agent a value from a list that isn't its own, and file it under
      // that agent's saved preferences. Not taken, as an edit is when there is
      // no connection here at all.
      if (connAgentType != null && connAgentType !== agentType) {
        return Promise.resolve(false)
      }
      touchActivity(contextKey)
      return connSetConfigOption(configId, valueId, opts).catch(
        (e: unknown) => {
          console.error("[ConnLifecycle] setConfigOption:", e)
          return true
        }
      )
    },
    [agentType, connAgentType, connSetConfigOption, contextKey, touchActivity]
  )

  return {
    conn,
    selectorsPending,
    selectorsLoading,
    autoConnectError,
    handleFocus,
    handleSend,
    handleSetConfigOption,
    handleCancel,
    admitting,
  }
}
