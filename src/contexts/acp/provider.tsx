"use client"

// The `AcpConnectionsProvider` component (intake, dispatch, actions).

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"
import { subscribe, getEventStream } from "@/lib/platform"
import type {
  AttachHandlers,
  EventStreamSubscription,
} from "@/lib/transport/types"
import {
  acpConnect,
  acpCursorTrustWorkspace,
  acpGetAgentStatus,
  acpPromptOutcome,
  acpSetMode,
  acpSetConfigOption,
  acpSetComposerMode,
  acpGoalControl,
  acpCancel,
  acpDisconnect,
  acpTouchConnection,
  acpGetSessionSnapshot,
  acpFollowConversation,
  openSettingsWindow,
  type PromptRewindTarget,
  type PromptSendWatch,
} from "@/lib/api"
import { TurnBusyError } from "@/lib/turn-busy"
import { denormalizeSnapshot } from "@/lib/snapshot-denormalize"
import { buildDelegationSeedEnvelopes } from "@/lib/delegation-seed"
import { asConnectionReplacedError } from "@/lib/connection-replaced"
import {
  isConnectionBusy,
  isConnectionGoneError,
} from "@/lib/connection-teardown"
import {
  holdRuntimeSession,
  selectConversationIdByConnection,
  setLiveTranscriptDriver,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { noteAgentFound } from "@/stores/conversation-source-store"
import type {
  AgentInstanceId,
  AgentRequest,
  GoalAction,
} from "@/lib/agent-contract"
import { CONVERSATION_SOURCE_CHANGED_EVENT } from "@/lib/api/sources"
import {
  getTranscriptSnapshot,
  subscribeAgentEvents,
} from "@/lib/api/transcript"
import { notifyRequestOpened, requestDelegated } from "@/lib/request-notify"
import type {
  AgentType,
  AcpAgentStatus,
  ActiveDelegationState,
  EventEnvelope,
  FollowedConversation,
  SessionFailureRecord,
  PromptHandle,
  PromptInputBlock,
} from "@/lib/types"
import {
  hasActiveRetryIncident,
  knownSessionFailureActions,
  sessionFailureCategoryLabelKey,
  sessionFailureNotice,
  type SessionFailureAction,
} from "@/lib/session-failures"
import { contentBlocksFromUserMessage } from "@/lib/user-message-blocks"
import { presentSessionNotice, splitHeadline } from "@/lib/session-notices"
import {
  acpErrorNotifiesDesktop,
  connectErrorCode,
  cursorUntrustedFolder,
  declinedTrustFolder,
  isFailedTurnVerdict,
  isSessionLoadFailure,
  isTurnFailureCode,
  rejectedPromptText,
  routeAcpError,
} from "@/lib/acp-error-presentation"
import { toErrorMessage } from "@/lib/app-error"
import { randomUUID } from "@/lib/utils"
import { dismissNotification, notify, type NotifyAction } from "@/lib/notify"
import { parseSourceError } from "@/lib/source-error"
import {
  admittedOrThrow,
  promptSendArgs,
  type PromptSendRequest,
} from "@/lib/extensions/acp-compat"
import type { SnapshotPatch } from "@/lib/snapshot-denormalize"
import { getAgentLabel, isCustomAgentType } from "@/lib/custom-agents"
import {
  localizeConfigOptionLabel,
  localizeConfigValueLabel,
} from "@/lib/agent-label-vocabulary"
import {
  CONNECTION_IDLE_TIMEOUT_MS,
  CONNECTION_KEEPALIVE_INTERVAL_MS,
  IDLE_SWEEP_INTERVAL_MS,
} from "@/lib/constants"
import {
  notifyDesktop,
  withDesktopNotificationsSuppressed,
} from "@/lib/desktop-notification"
import { sessionNotificationPayload } from "@/lib/notification-session"
import {
  playEventSound,
  primeNotificationSoundOutput,
  withEventSoundsSuppressed,
} from "@/lib/notification-sound"
import {
  requestWindowAttention,
  withWindowAttentionSuppressed,
} from "@/lib/window-attention"
import {
  getSavedPrefsForConnect,
  saveConfigPreference,
} from "@/lib/selector-prefs-storage"
import { rememberAdvertisedCommands } from "@/lib/advertised-commands-store"
import { blockingPrompts } from "@/lib/blocking-prompts"
import {
  buildAttentionIndex,
  EMPTY_ATTENTION_INDEX,
  sameAttentionIndex,
  type AttentionCandidate,
} from "@/lib/conversation-attention"
import { rememberModelLabels } from "@/lib/model-label-store"
import { useActiveFolder } from "@/contexts/active-folder-context"
import type { ConnectionState } from "@/contexts/acp/types"
import type { Action } from "@/contexts/acp/reducer-actions"
import {
  AgentEventIntake,
  MAX_BUFFERED_UNMAPPED_EVENTS_PER_CONNECTION,
  MAX_BUFFERED_UNMAPPED_CONNECTIONS,
} from "@/contexts/acp/intake"
import {
  connectionOnRequestedSource,
  requestedSource,
  rowOf,
  sameConnectRequest,
  sourceArgument,
  sourceToReopen,
  MAX_RECONNECT_SETTLE_WAITS,
  CONNECT_SETTLE_WAIT_TIMEOUT_MS,
  CONNECT_QUESTION_TIMEOUT_MS,
  SWITCH_ANSWER_TIMEOUT_MS,
  BRIEF_CONNECTION_MS,
  createAlertedError,
  isAlertedError,
  connectErrorNotificationKey,
  type ConnectRequest,
} from "@/contexts/acp/connection"
import { EMPTY_BACKGROUND_TASKS } from "@/contexts/acp/background"
import {
  SESSION_UUID,
  type TurnFailurePart,
  type TurnFailureState,
} from "@/contexts/acp/lifecycle"
import { connectionsReducer, getAffectedKey } from "@/contexts/acp/reducer"
import {
  ConnectionStoreContext,
  type ConnectPendingInfo,
  type ConnectErrorInfo,
  type InternalStore,
  type ConnectionStoreApi,
} from "@/contexts/acp/store-context"
import {
  AcpActionsContext,
  type AcpActionsValue,
  type PickTaken,
} from "@/contexts/acp/actions-context"
import {
  AcpEventSubscriberContext,
  type EventSubscriberRef,
  type AcpEventSubscriberApi,
} from "@/contexts/acp/event-subscribers"

/**
 * Backend connection id → the store key it lives under, so a delegated child
 * (keyed by its own connection id) can be walked up to the top-level
 * connection whose conversation the user actually has to open. Several keys
 * can share one connection id (a tab viewing a work task's connection and that
 * task's transcript dialog, attached as a self-parented child), so a top-level
 * entry wins over a child one: the walk must land on a row, not loop back into
 * the viewer.
 */
function keysByConnectionId(
  connections: ReadonlyMap<string, ConnectionState>
): Map<string, string> {
  const keys = new Map<string, string>()
  for (const [key, conn] of connections) {
    const existing = keys.get(conn.connectionId)
    if (
      existing === undefined ||
      (!conn.isDelegationChild && connections.get(existing)?.isDelegationChild)
    ) {
      keys.set(conn.connectionId, key)
    }
  }
  return keys
}

/**
 * The key whose conversation answers for the connection under `key`: `key`
 * itself for a top-level connection. A sub-agent's prompt is answered from the
 * PARENT conversation's delegation card, so a delegated child walks up its
 * parents (child → child → root) to the root's key. `undefined` when there is
 * no row to answer from: a self-parented child (a work-task transcript VIEWER,
 * whose tab, when one shares its connection, carries the prompt itself), a
 * parent this window does not hold, a malformed cycle, or a root that is gone.
 */
function answeringKeyOf(
  connections: ReadonlyMap<string, ConnectionState>,
  keyByConnectionId: ReadonlyMap<string, string>,
  key: string
): string | undefined {
  const conn = connections.get(key)
  if (!conn) return undefined
  if (!conn.isDelegationChild) return key
  if (conn.parentConnectionId === conn.connectionId) return undefined
  let ownerKey: string | undefined = key
  let cursor: ConnectionState = conn
  const seen = new Set<string>()
  while (cursor.isDelegationChild && ownerKey !== undefined) {
    if (seen.has(ownerKey)) return undefined
    seen.add(ownerKey)
    const parentKey: string | undefined = cursor.parentConnectionId
      ? keyByConnectionId.get(cursor.parentConnectionId)
      : undefined
    const parent =
      parentKey !== undefined ? connections.get(parentKey) : undefined
    ownerKey = parent ? parentKey : undefined
    if (parent) cursor = parent
  }
  if (cursor.status === "disconnected" || cursor.status === "error") {
    return undefined
  }
  return ownerKey
}

/** The provider's intake, over the runtime store's transcripts. Where a
 *  connection shows and what hears of its requests, the provider sets once it
 *  is mounted (`setHost`). */
function createAgentIntake(): AgentEventIntake {
  return new AgentEventIntake({
    conversationsOf: () => [],
    // Nothing else would load it again while the conversation is quiet, so a
    // lost answer is asked for until it comes. A connection that ended
    // meanwhile is an answer too.
    fetchSnapshot: (connectionId, since) =>
      getTranscriptSnapshot(connectionId, {
        untilAnswered: true,
        timeoutMs: CONNECT_QUESTION_TIMEOUT_MS,
        since,
      }),
    setTranscript: (conversationId, transcript) =>
      useConversationRuntimeStore
        .getState()
        .actions.setTranscript(conversationId, transcript),
    onSnapshotFailed: (conversationId, error) =>
      useConversationRuntimeStore
        .getState()
        .actions.liveTranscriptFailed(conversationId, error),
    applyEvents: (conversationId, connectionId, batch) =>
      useConversationRuntimeStore
        .getState()
        .actions.applyAgentEvents(conversationId, connectionId, batch),
    currentTranscript: (conversationId) =>
      useConversationRuntimeStore
        .getState()
        .byConversationId.get(conversationId)?.transcript ?? null,
    onRequestOpened: () => {},
  })
}

// ── Provider ──

export function AcpConnectionsProvider({ children }: { children: ReactNode }) {
  const t = useTranslations("Folder.chat.acpConnections")
  // Separate namespace: the agent-supplied vocabulary this provider has to
  // re-label lives under its own catalogue (see `lib/agent-label-vocabulary`).
  const vocabularyT = useTranslations("AgentVocabulary")
  const tChat = useTranslations("Folder.chat")
  const tFailure = useTranslations("Folder.chat.sessionFailure")
  const { activeFolder: folder } = useActiveFolder()
  const folderNameRef = useRef(folder?.name)
  useEffect(() => {
    folderNameRef.current = folder?.name
  }, [folder?.name])
  // Depth > 0 while REPLAYED envelopes are being applied (see `onReplay`):
  // `handleMappedEvent` then treats them like echoes and skips the one-shot
  // effects — toasts, sounds, OS notifications — while the store catches up.
  const envelopeEffectsMutedRef = useRef(0)
  // contextKey → the conversation view's answer to a failure notification's
  // "retry" / "new session" (see `registerSessionFailureActions`).
  const sessionFailureActionsRef = useRef(
    new Map<string, (action: SessionFailureAction) => void>()
  )
  // connectionId → what its current turn has told about its failures (see
  // `notifyTurnFailure`); retired when the next prompt starts.
  const turnFailuresRef = useRef(new Map<string, TurnFailureState>())
  const turnFailureSerialRef = useRef(0)

  // Notification sounds: browsers only open audio output from inside a user
  // gesture, so start watching for one now. The user's ordinary first click in
  // the workspace unlocks it, well before an agent event needs it — otherwise
  // the session's first cue is lost (the Settings preview cannot stand in for
  // it: that is a different window with its own audio context). No-op while
  // sounds are disabled.
  useEffect(() => primeNotificationSoundOutput(), [])

  // Ref-based store — mutations don't trigger React state updates
  const storeRef = useRef<InternalStore>({
    connections: new Map(),
    connectPending: new Map(),
    connectErrors: new Map(),
    activeKey: null,
    keyListeners: new Map(),
    activeKeyListeners: new Set(),
    attention: EMPTY_ATTENTION_INDEX,
    attentionListeners: new Set(),
  })

  // connectionId → the contextKeys whose events are routed from the legacy
  // global `acp://event` listener. Attach-protocol connections (web mode)
  // bypass this entirely — their events are routed by the per-subscription
  // handlers registered in `attachSubscriptionsRef`.
  //
  // One-to-MANY, deliberately. Several surfaces can watch the SAME backend
  // connection at once: a conversation tab plus the work-task transcript
  // viewer (`attachDelegationChild` routes the task's own connection under
  // `contextKey === connectionId`), two split tiles on one conversation, a
  // viewer attach racing an owner re-spawn. While this was a 1:1 Map the last
  // attach silently STOLE routing from the earlier surface and the first
  // detach DELETED routing the surviving surface still depended on. Either way
  // the abandoned surface keeps a live-looking `prompting` ConnectionState that
  // no event can ever settle — and every recovery path (connect()'s fast
  // return, the idle sweep, the keepalive touch) only acts on
  // `disconnected`/`error`, so the tab is stuck on "responding" with a dead
  // Stop button until the app restarts. Always mutate through
  // `bindConnectionRoute` / `releaseConnectionRoute`.
  const reverseMapRef = useRef(new Map<string, Set<string>>())
  // A snapshot may still be pending when its surface closes. Its firehose
  // capture belongs to that surface, not to the lifetime of the IPC promise.
  const hydrationEchoOwnersRef = useRef(
    new Map<string, { connectionId: string; cancel: () => void }>()
  )
  const cancelHydrationEchoes = useCallback(
    (contextKey: string, connectionId?: string) => {
      const owner = hydrationEchoOwnersRef.current.get(contextKey)
      if (owner && (!connectionId || owner.connectionId === connectionId)) {
        owner.cancel()
      }
    },
    []
  )
  const cancelAllHydrationEchoes = useCallback(() => {
    for (const owner of Array.from(hydrationEchoOwnersRef.current.values())) {
      owner.cancel()
    }
  }, [])

  /** Route `connectionId`'s firehose events to `contextKey` too. Idempotent. */
  const bindConnectionRoute = useCallback(
    (connectionId: string, contextKey: string) => {
      const keys = reverseMapRef.current.get(connectionId)
      if (keys) keys.add(contextKey)
      else reverseMapRef.current.set(connectionId, new Set([contextKey]))
    },
    []
  )

  /**
   * Drop ONLY this surface's route and any snapshot capture it still owns.
   * A hydrating surface may not have a route yet. Every OTHER surface
   * watching or hydrating the same connection remains intact.
   */
  const releaseConnectionRoute = useCallback(
    (connectionId: string, contextKey: string) => {
      cancelHydrationEchoes(contextKey, connectionId)
      const keys = reverseMapRef.current.get(connectionId)
      if (!keys) return
      keys.delete(contextKey)
      if (keys.size === 0) reverseMapRef.current.delete(connectionId)
    },
    [cancelHydrationEchoes]
  )

  // contextKey → active EventStream subscription handle. Populated only for
  // connections established via the Subscribe-with-Snapshot attach
  // protocol (web + remote-desktop). Used to (a) detach on disconnect /
  // tab close, and (b) re-attach with the current cursor when a connection
  // is rekeyed (orphan rescue) so handlers reference the new contextKey.
  const attachSubscriptionsRef = useRef(
    new Map<string, EventStreamSubscription>()
  )

  // contextKey → how many times an entry has been REKEYed OUT of it (orphan
  // rescue moving a connection to its canonical key). `connect()` samples this
  // across its awaits: when its entry is gone afterwards it has to know WHY,
  // and the store's current shape can't say. "Rekeyed away" means another key
  // owns the connection now and this call must stand down — continuing would
  // reach its own orphan rescue and drag the connection back. "Simply gone"
  // (the attach handler's `connection_gone`, a terminal event) means nobody
  // holds it and this call must go on and build one. Inferring either from
  // who currently references the id gets both wrong: two surfaces can legally
  // share an id via backend dedup, and a rekey destination can itself be torn
  // down before the sampler resumes.
  const rekeyGenerationRef = useRef(new Map<string, number>())

  // Open tab keys — updated by child TabProvider via registerOpenTabKeys
  const openTabKeysRef = useRef(new Set<string>())
  // Live surfaces that are NOT tabs, by source. Tabs were the only place a
  // conversation could be live when `openTabKeysRef` was written; the canvas
  // put expanded conversation cards on a board instead, and a surface the idle
  // sweep can't see gets its agent disconnected out from under the user after
  // CONNECTION_IDLE_TIMEOUT_MS while the card is still on screen. Keyed by
  // source so two registrars never clobber each other's set.
  const extraLiveKeysRef = useRef(new Map<string, Set<string>>())

  /** Every contextKey a visible surface is currently holding open. */
  const heldOpenKeys = useCallback((): Set<string> => {
    if (extraLiveKeysRef.current.size === 0) return openTabKeysRef.current
    const all = new Set(openTabKeysRef.current)
    for (const keys of extraLiveKeysRef.current.values()) {
      for (const key of keys) all.add(key)
    }
    return all
  }, [])

  // Guard against concurrent connect() calls: the one in flight per key. Its
  // `stop` ends it once nobody wants what it asks for (its surface closed or
  // reconnects, or a different request waits behind it): over a dead network
  // its answer may be a long time coming.
  const connectingKeysRef = useRef(
    new Map<string, { request: ConnectRequest; stop: AbortController }>()
  )
  const pendingConnectRequestsRef = useRef(new Map<string, ConnectRequest>())
  // Last params `connect()` was called with, per contextKey — kept AFTER the
  // connection is gone (teardown removes the store entry entirely, so a
  // `disconnected` / `error` composer has nothing left to reconnect from).
  // Recorded even for attempts that fail, which is exactly the `error` case the
  // status popover's Reconnect button has to serve.
  //
  // Backend-RESOLVED identity is folded back in as it arrives (see
  // `rememberResolvedIdentity`): a new conversation connects with no sessionId
  // at all, so the request as issued would reconnect into a FRESH session and
  // silently abandon the conversation's history.
  const lastConnectParamsRef = useRef(new Map<string, ConnectRequest>())
  // How many `connect()` calls each contextKey has seen. A notification whose
  // action reopens a session captures it, so a late click can tell the
  // request it was raised for from one the surface made since (another
  // folder, another agent) — `lastConnectParamsRef` alone holds only the
  // latest.
  const connectAttemptsRef = useRef(new Map<string, number>())
  // The connect that made each key's connection, until its first snapshot is
  // here. A connection that is gone before that is asked for under the same id
  // once more: the backend then says why its agent didn't start.
  const unseenConnectsRef = useRef(
    new Map<string, { request: ConnectRequest; requestId: string }>()
  )
  // When each key's connection was opened, and how many in a row were lost
  // soon after (see `connectionLost`).
  const openedRef = useRef(new Map<string, { at: number; brief: number }>())
  // Connections being ended for a surface that let go of them, by key.
  const endingRef = useRef(new Map<string, Promise<unknown>>())
  // What a message on its way starts where nothing was connected, by key (see
  // `sendWithoutConnection`).
  const startedBySendRef = useRef(new Map<string, ConnectPendingInfo>())
  // The surfaces whose conversation went on at another connection than `left`
  // (`null`: they had none), while that one is looked up (see `follow`).
  const followingRef = useRef(
    new Map<
      string,
      { left: string | null; stop: AbortController; done: Promise<void> }
    >()
  )
  // Resolvers waiting for an in-flight connect() on a key to settle. Only a
  // user-driven `reconnect` uses this: connect() parks a same-parameter request
  // in `pendingConnectRequestsRef` and its `finally` then DROPS it as a
  // duplicate, so a reconnect landing mid-connect would vanish silently.
  const connectSettledWaitersRef = useRef(new Map<string, Array<() => void>>())
  const connectRef = useRef<AcpActionsValue["connect"] | null>(null)
  // `reconnect` for callbacks created before it is (a connect failure's
  // "Retry").
  const reconnectRef = useRef<AcpActionsValue["reconnect"] | null>(null)
  // `follow`, for the events that come in ahead of it.
  const followRef = useRef<
    ((contextKey: string, left: string | null) => Promise<void>) | null
  >(null)

  /**
   * The `agent://event` intake: snapshot first, envelopes on top, onto the
   * runtime store's transcripts (see `AgentEventIntake`), and every
   * connection's open requests. One per provider; built ahead of the
   * callbacks it calls back into, which it is given once mounted
   * (`setHost`, below).
   */
  const [agentIntake] = useState(createAgentIntake)
  /**
   * Rebuild the `conversation → blocking prompt` index from every connection
   * this window holds, and wake the whole-list subscribers only when the marks
   * actually changed.
   *
   * The prompts are the intake's open requests per connection
   * (`openRequestsOf`): a `request.open`, its resolution or withdrawal, a
   * snapshot that replaces them, a session that ends. The intake calls this
   * whenever they change, and `dispatch` after each accepted action, which
   * moves the connections the marks are walked through.
   *
   * The conversation id comes off `lastConnectParamsRef`, NOT off an open tab:
   * a connection outlives its tab (closing a tab whose agent is still busy
   * keeps it running), and that background case is the whole point. The ref
   * holds the id `connect()` was given plus the one a first send linked
   * (`conversation_linked`), both remembered past the surface.
   */
  const refreshAttention = useCallback(() => {
    const store = storeRef.current
    const keyByConnectionId = keysByConnectionId(store.connections)
    // The runtime conversation a connection shows in, for the cards' sake.
    const runtime = useConversationRuntimeStore.getState()
    const candidates: AttentionCandidate[] = []
    for (const [key, conn] of store.connections) {
      // A connection known to be gone can no longer be answered.
      if (conn.status === "disconnected" || conn.status === "error") continue
      // Its open requests as the intake keeps them — shown in a
      // conversation or not, so a sub-agent nobody opened still counts.
      const requests = agentIntake.openRequestsOf(conn.connectionId)
      if (requests.length === 0) continue
      const prompts = blockingPrompts(
        requests,
        selectConversationIdByConnection(runtime, conn.connectionId)
      )
      const ownerKey = answeringKeyOf(store.connections, keyByConnectionId, key)
      if (ownerKey === undefined) continue
      candidates.push({
        conversationId:
          lastConnectParamsRef.current.get(ownerKey)?.conversationId,
        prompts,
      })
    }
    const next = buildAttentionIndex(candidates)
    if (sameAttentionIndex(store.attention, next)) return
    store.attention = next
    for (const cb of store.attentionListeners) cb()
  }, [agentIntake])

  /**
   * Fold backend-resolved identity into the remembered connect params.
   *
   * `connect()` records what the CALLER asked for, and for a new conversation
   * that request carries no `sessionId` / `conversationId` — the backend mints
   * them later and they only ever land on the store entry. But the entry is
   * exactly what disappears when a connection is removed WITHOUT a user
   * teardown (backend GC via `connection_gone`, the idle sweep, the unmount
   * cleanup), which is the main way a composer ends up needing Reconnect. With
   * only the original request left, that button would start a fresh ACP session
   * instead of resuming the conversation.
   *
   * No-op when nothing was remembered for the key: `agentType` alone makes a
   * request reconnectable, and it can only come from `connect()`.
   */
  const rememberResolvedIdentity = useCallback(
    (
      contextKey: string,
      patch: {
        sessionId?: string
        conversationId?: number
        agentType?: AgentType
      }
    ) => {
      const remembered = lastConnectParamsRef.current.get(contextKey)
      if (!remembered) return
      lastConnectParamsRef.current.set(contextKey, { ...remembered, ...patch })
      // A connection that was parked on a prompt before its conversation id was
      // known (a brand-new conversation answers a question in its first turn)
      // becomes markable exactly now — no `dispatch` follows this event, so
      // nothing else would fold it in.
      if (patch.conversationId != null) refreshAttention()
    },
    [refreshAttention]
  )

  /**
   * Snapshot the live entry's resolved identity into the remembered params
   * immediately BEFORE that entry goes away.
   *
   * Identity reaches the entry by several routes — the `session_started` event,
   * a snapshot hydrate on a cold attach (where the event was already consumed
   * before this client attached, so it is never replayed), a replayed event —
   * but it leaves by exactly one: the entry being removed. Capturing at the
   * single exit covers every route in, including ones added later.
   */
  const captureIdentityBeforeRemoval = useCallback(
    (contextKey: string) => {
      const sessionId = storeRef.current.connections.get(contextKey)?.sessionId
      if (!sessionId) return
      rememberResolvedIdentity(contextKey, { sessionId })
    },
    [rememberResolvedIdentity]
  )

  /**
   * An OS notification payload naming the session `contextKey` serves (see
   * `sessionNotificationPayload`).
   *
   * Its conversation is the one `connect()` was given or a first send linked
   * (`conversation_linked`) — both remembered past the surface itself, which
   * is when this matters: a tab closed while its agent is still busy keeps
   * its connection, and the turn finishes under a tab id that no longer
   * exists. Not the agent's session id: a Claude `/clear` re-points the row's
   * `external_id` while the ACP session keeps its own.
   */
  const sessionNotification = useCallback(
    (contextKey: string, content: { body: string; redactedBody?: string }) =>
      sessionNotificationPayload(
        contextKey,
        lastConnectParamsRef.current.get(contextKey)?.conversationId,
        folderNameRef.current,
        content
      ),
    []
  )

  type ConnectBlockState =
    | { kind: "none"; reason: "" }
    | {
        kind: "missing_config" | "disabled" | "unavailable"
        reason: string
      }

  const resolveConnectBlockState = useCallback(
    (agent: AcpAgentStatus | null): ConnectBlockState => {
      if (!agent) {
        return { kind: "missing_config", reason: t("blocked.missingConfig") }
      }

      const agentLabel = getAgentLabel(agent.agent_type)
      if (!agent.enabled) {
        return {
          kind: "disabled",
          reason: t("blocked.disabled", { agent: agentLabel }),
        }
      }

      if (!agent.available) {
        return {
          kind: "unavailable",
          reason: t("blocked.unavailable", { agent: agentLabel }),
        }
      }

      // Whether it is installed is the backend's to say when it starts the
      // agent: one found on this machine can start though its version is
      // unknown.
      return { kind: "none", reason: "" }
    },
    [t]
  )

  // contextKey → the views showing that key's connection transcript
  // (`bindTranscriptView`), one entry per binder so each releases only its
  // own: a tab and a sub-agent dialog can bind the same key and conversation.
  // A key no view binds falls back to the conversation `connect()` was given.
  const transcriptViewsRef = useRef(
    new Map<string, Array<{ conversationId: number }>>()
  )
  // Delegated child connection → its conversation, off `delegation_started`
  // (live or re-seeded from the parent's snapshot). A child attached with no
  // view open on it still loads its transcript under that conversation, so
  // a request it is already parked on reaches this window. Never stale: a
  // child connection keeps its conversation for its whole life.
  const childConversationsRef = useRef(new Map<string, number>())

  // Activity tracking (no re-renders)
  const lastActivityRef = useRef(new Map<string, number>())
  const pendingUnmappedEventsRef = useRef(new Map<string, EventEnvelope[]>())
  const listenerReadyRef = useRef(false)
  const listenerReadyWaitersRef = useRef<Array<() => void>>([])
  // Set of refs (not callbacks) so unmount cleanup matches the original
  // registration even when caller-side handler identity changes per render.
  // Populated by the `useAcpEvent` hook; read by the primary `acp://event`
  // listener and the buffered-events replay loop. The set is created once as
  // part of the context value (`eventSubscriberApi`), so the provider can hand
  // it out without reading the ref during render.
  const [eventSubscriberApi] = useState<AcpEventSubscriberApi>(() => ({
    subscribers: new Set(),
  }))
  const eventSubscribersRef = useRef<Set<EventSubscriberRef>>(
    eventSubscriberApi.subscribers
  )

  // ── Notify helpers ──

  const notifyKeyListeners = useCallback((key: string) => {
    const listeners = storeRef.current.keyListeners.get(key)
    if (listeners) {
      for (const cb of listeners) cb()
    }
  }, [])

  const notifyAllKeyListeners = useCallback(() => {
    for (const [, listeners] of storeRef.current.keyListeners) {
      for (const cb of listeners) cb()
    }
  }, [])

  const notifyActiveKeyListeners = useCallback(() => {
    for (const cb of storeRef.current.activeKeyListeners) cb()
  }, [])

  /**
   * Publish (or retire) the in-flight-`connect()` marker for a key and wake its
   * subscribers. Rides the SAME per-key listener set as the connections map, so
   * a surface watching one key observes the pending → entry handover as one
   * continuous stream rather than two stores it has to reconcile.
   */
  const setConnectPending = useCallback(
    (key: string, info: ConnectPendingInfo | null) => {
      const { connectPending } = storeRef.current
      if (info === null) {
        if (!connectPending.delete(key)) return
      } else {
        connectPending.set(key, info)
      }
      notifyKeyListeners(key)
    },
    [notifyKeyListeners]
  )

  /** Publish (or retire) why the last `connect()` for a key failed — see
   *  `ConnectErrorInfo`. Same per-key listener set as `setConnectPending`.
   *  Retiring one (a new attempt starting, the surface letting go) also takes
   *  its notification's toast off the screen: it no longer says what is true,
   *  and its Retry would act on nothing. */
  const setConnectError = useCallback(
    (key: string, info: ConnectErrorInfo | null) => {
      const { connectErrors } = storeRef.current
      if (info === null) {
        if (!connectErrors.delete(key)) return
        dismissNotification(connectErrorNotificationKey(key))
      } else {
        connectErrors.set(key, info)
      }
      notifyKeyListeners(key)
    },
    [notifyKeyListeners]
  )

  /**
   * Tell the user a `connect()` failed — the notification that goes with
   * `setConnectError` (which the connection-status heart shows). "Open Agents
   * settings" when the fix lives there; "Retry" re-runs the connect, on the
   * toast only, and only while this failure is still the key's latest — the
   * surface closing or a newer attempt starting retires it, and a retry then
   * would spawn an agent for a tab that is gone, or race the attempt running.
   */
  const notifyConnectError = useCallback(
    (contextKey: string, info: ConnectErrorInfo) => {
      const actions: NotifyAction[] = []
      if (info.opensAgentSettings) {
        actions.push({
          label: t("actions.openAgentsSettings"),
          onClick: () => {
            openSettingsWindow("agents", { agentType: info.agentType }).catch(
              (err) => {
                console.error("[AcpConnections] open agent settings:", err)
              }
            )
          },
        })
      }
      actions.push({
        label: t("actions.retry"),
        onClick: () => {
          if (storeRef.current.connectErrors.get(contextKey) !== info) return
          void reconnectRef.current?.(contextKey).catch(() => {
            // A failed retry publishes (and notifies) its own failure.
          })
        },
        toastOnly: true,
      })
      notify({
        level: "error",
        key: connectErrorNotificationKey(contextKey),
        title: info.title,
        description: info.detail,
        actions,
      })
    },
    [t]
  )

  /**
   * The "Trust folder" of Cursor's trust refusal
   * (`cursor_workspace_trust_required`): the user's explicit decision, and the
   * only way codeg trusts a folder for Cursor — it writes the marker Cursor's
   * own interactive prompt writes.
   *
   * Then the session is opened again, the way the connect failure's Retry does
   * it, but only while the surface is still where the refusal left it: holding
   * the refused connection, ended — or, once the backend has collected that
   * connection (`connection_gone` removes the entry), still open with no
   * connect made since the refused one. A surface that closed, or that has
   * since moved on to another connection or request, must not be restarted
   * by a late click.
   * Otherwise the user is told to send their message again.
   */
  const trustCursorFolder = useCallback(
    async ({
      contextKey,
      connectionId,
      attempt,
      refused,
      refusalKey,
      path,
      agentLabel,
    }: {
      contextKey: string
      /** The refused connection, when the surface held one. */
      connectionId: string | undefined
      /** The surface's `connect()` count when the refusal arrived. */
      attempt: number | undefined
      /**
       * The refused connection's agent and folder. The count alone can be a
       * newer request's — the surface may have switched agents while this one
       * was still opening — so the request a reopen would make must also be
       * for what was refused.
       */
      refused: { agentType: AgentType; workingDir: string | null } | undefined
      /** The refusal's notification, taken down once the folder is trusted. */
      refusalKey: string
      path: string
      agentLabel: string
    }) => {
      const key = `cursor-trust:${path}`
      try {
        await acpCursorTrustWorkspace(path)
      } catch (err) {
        notify({
          level: "error",
          key,
          title: t("cursorTrust.failed", { path }),
          description: toErrorMessage(err),
        })
        return
      }
      dismissNotification(refusalKey)
      // Whichever way the surface holds it, it must still be waiting on the
      // refused request: nothing connecting, no connect since, and the
      // request a reopen would make is for the refused agent and folder.
      const remembered = lastConnectParamsRef.current.get(contextKey)
      const sameRequest =
        !connectingKeysRef.current.has(contextKey) &&
        attempt !== undefined &&
        connectAttemptsRef.current.get(contextKey) === attempt &&
        refused !== undefined &&
        remembered?.agentType === refused.agentType &&
        (remembered.workingDir ?? null) === refused.workingDir
      const conn = storeRef.current.connections.get(contextKey)
      const reopen =
        sameRequest &&
        (conn
          ? connectionId !== undefined &&
            conn.connectionId === connectionId &&
            (conn.status === "error" || conn.status === "disconnected")
          : heldOpenKeys().has(contextKey))
      notify({
        level: "info",
        key,
        title: t("cursorTrust.trusted", { agent: agentLabel, path }),
        description: reopen
          ? t("cursorTrust.reconnecting", { agent: agentLabel })
          : t("cursorTrust.sendAgain"),
      })
      if (reopen) {
        void reconnectRef.current?.(contextKey).catch(() => {
          // A failed reconnect publishes (and notifies) its own failure.
        })
      }
    },
    [heldOpenKeys, t]
  )

  // ── Dispatch (replaces useReducer dispatch) ──

  /**
   * The runtime conversations a key shows its connection's transcript in:
   * those its views bound, else the one its `connect()` was given, else —
   * for a delegated child — the child's own conversation.
   */
  const conversationsOfKey = useCallback(
    (key: string, conn: ConnectionState): number[] => {
      const views = transcriptViewsRef.current.get(key)
      if (views && views.length > 0) {
        return views.map((view) => view.conversationId)
      }
      const conversationId =
        lastConnectParamsRef.current.get(key)?.conversationId ??
        (conn.isDelegationChild
          ? childConversationsRef.current.get(conn.connectionId)
          : undefined)
      return conversationId != null ? [conversationId] : []
    },
    []
  )

  /** The runtime conversations showing `connectionId`'s transcript, over
   *  every key the connection lives under. */
  const conversationsOfConnection = useCallback(
    (connectionId: string): number[] => {
      const found: number[] = []
      for (const [key, conn] of storeRef.current.connections) {
        if (conn.connectionId !== connectionId) continue
        for (const conversationId of conversationsOfKey(key, conn)) {
          if (!found.includes(conversationId)) found.push(conversationId)
        }
      }
      return found
    },
    [conversationsOfKey]
  )

  /** The live connection a runtime conversation's transcript follows. */
  const connectionOfConversation = useCallback(
    (conversationId: number): string | null => {
      for (const [key, conn] of storeRef.current.connections) {
        if (conn.status === "disconnected" || conn.status === "error") continue
        if (conversationsOfKey(key, conn).includes(conversationId)) {
          return conn.connectionId
        }
      }
      return null
    },
    [conversationsOfKey]
  )

  /** Remember the conversation of each delegated child `envelope` starts,
   *  before the delegation subscribers attach the child. */
  const rememberDelegationChild = useCallback((envelope: EventEnvelope) => {
    if (envelope.type !== "delegation_started") return
    if (envelope.child_conversation_id > 0) {
      childConversationsRef.current.set(
        envelope.child_connection_id,
        envelope.child_conversation_id
      )
    }
  }, [])

  // Connections whose transcript reloads once the current task is done: an
  // attach stream that (re)attaches — a session snapshot, a replayed gap —
  // follows a transport that may have dropped `agent://event` envelopes too,
  // with no later one to reveal the gap. Collected so that the surfaces of
  // one connection reattaching together load its snapshot once; a load
  // already under way (the connection's first) is joined, and followed by
  // another only when it ends before the attach did (`requireSeq`). Kept with
  // the `seq` those attaches were answered at (the furthest; none when one of
  // them named none): a transcript that already reaches it has lost nothing,
  // and stays as it is, with the older turns the user paged in.
  const reattachReloadsRef = useRef<Map<string, number | undefined> | null>(
    null
  )
  const reloadAfterReattach = useCallback(
    (connectionId: string, answeredSeq: number | undefined) => {
      let pending = reattachReloadsRef.current
      if (pending === null) {
        const batch = new Map<string, number | undefined>()
        pending = batch
        reattachReloadsRef.current = batch
        queueMicrotask(() => {
          reattachReloadsRef.current = null
          for (const [id, seq] of batch) {
            if (seq !== undefined && agentIntake.isCurrent(id, seq)) continue
            void agentIntake.bind(id)
          }
        })
      }
      const other = pending.has(connectionId)
        ? pending.get(connectionId)
        : answeredSeq
      pending.set(
        connectionId,
        other === undefined || answeredSeq === undefined
          ? undefined
          : Math.max(other, answeredSeq)
      )
    },
    [agentIntake]
  )

  /** Whether the connection's dispatching assistant answers `request` for
   *  the owner (personal agent 7.3.1): then it is not announced here. */
  const requestDelegatedOn = useCallback(
    (connectionId: string, request: AgentRequest): boolean => {
      let delegate: ConnectionState["askDelegate"] = null
      for (const conn of storeRef.current.connections.values()) {
        if (conn.connectionId === connectionId && conn.askDelegate) {
          delegate = conn.askDelegate
          break
        }
      }
      return requestDelegated(delegate, request)
    },
    []
  )

  // A request this client had not seen opened: its sound, and unless the
  // dispatching assistant answers it, the OS notification — titled like the
  // session's other notifications. A sub-agent nobody opened is announced
  // under the conversation that answers for it (its root parent's), as its
  // prompt marks that row. Of a connection this window doesn't hold (another
  // window's, a task's, a session an assistant leads) it says nothing: whoever
  // leads that one tells of it.
  const announceRequest = useCallback(
    (
      connectionId: string,
      request: AgentRequest,
      conversationId: number | null
    ): void => {
      const connections = storeRef.current.connections
      const keyByConnectionId = keysByConnectionId(connections)
      const key = keyByConnectionId.get(connectionId)
      if (key === undefined) return
      const answeringKey = answeringKeyOf(connections, keyByConnectionId, key)
      const session =
        conversationId === null
          ? undefined
          : useConversationRuntimeStore
              .getState()
              .byConversationId.get(conversationId)
      const rowId =
        session?.dbConversationId ??
        (conversationId !== null && conversationId > 0
          ? conversationId
          : undefined) ??
        (answeringKey === undefined
          ? undefined
          : lastConnectParamsRef.current.get(answeringKey)?.conversationId) ??
        0
      notifyRequestOpened(rowId, request, {
        visible: requestDelegatedOn(connectionId, request),
        title: sessionNotification(answeringKey ?? key, { body: "" }).title,
      })
    },
    [requestDelegatedOn, sessionNotification]
  )

  const dispatch = useCallback(
    (action: Action) => {
      const prev = storeRef.current.connections
      const next = connectionsReducer(prev, action)
      if (next === prev) return // no change

      if (action.type === "EVENT_APPLIED") {
        // Internal seq-dedup cursor only (`useConnection` already ignores
        // `lastAppliedSeq`): it cannot delete keys, touch attention, or change
        // any rendered snapshot. Skip the prev-key scan, the attention walk
        // and the per-token subscriber fan-out.
        storeRef.current.connections = next
        return
      }

      storeRef.current.connections = next

      // The transcript intake follows the connections: one that appears under
      // a key (or moves to another id) loads its transcript snapshot; one no
      // key holds any more is released.
      const liveIds = new Set<string>()
      for (const conn of next.values()) liveIds.add(conn.connectionId)
      const heldIds = new Set<string>()
      for (const conn of prev.values()) {
        heldIds.add(conn.connectionId)
        if (!liveIds.has(conn.connectionId)) {
          agentIntake.release(conn.connectionId)
        }
      }
      for (const [key, conn] of next) {
        const before = prev.get(key)
        if (before?.connectionId !== conn.connectionId) {
          // What this window's own agent asked as it started, before the
          // connection was known here, is told now. What one that another
          // window leads asked before this one joined isn't news.
          if (
            !conn.isViewer &&
            !conn.isDelegationChild &&
            !heldIds.has(conn.connectionId)
          ) {
            const asked = agentIntake.openRequestsOf(conn.connectionId)
            for (const request of asked) {
              announceRequest(conn.connectionId, request, null)
            }
          }
          void agentIntake.bind(conn.connectionId)
        }
        // Its session ended: nothing it asked can be answered any more.
        const ended = conn.status === "disconnected" || conn.status === "error"
        if (ended && before?.status !== conn.status) {
          agentIntake.clearRequests(conn.connectionId)
        }
      }

      // Fold the new state into the attention index: every accepted action
      // may have added, moved or cleared a prompt.
      refreshAttention()

      // A list the connection now advertises is also what its folder's
      // transcripts badge until the next connection there advertises (see
      // `advertised-commands-store`). Read off the reducer's result like the
      // rest of this block, so the live `available_commands` event and a
      // snapshot carrying the list are one path. Filed under the connection's
      // OWN agent and cwd, never a tab's selection, which can lag an agent
      // switch and would file one agent's commands under another.
      const rememberCommands = (key: string) => {
        const nextConn = next.get(key)
        if (!nextConn?.availableCommands) return
        if (nextConn.availableCommands === prev.get(key)?.availableCommands) {
          return
        }
        rememberAdvertisedCommands(
          nextConn.agentType,
          nextConn.workingDir,
          nextConn.availableCommands
        )
      }

      if (action.type === "REMOVE_ALL") {
        notifyAllKeyListeners()
      } else if (action.type === "REKEY_CONNECTION") {
        notifyKeyListeners(action.fromKey)
        notifyKeyListeners(action.toKey)
      } else {
        const key = getAffectedKey(action)
        if (key) {
          notifyKeyListeners(key)
          rememberCommands(key)
        }
      }
    },
    [
      agentIntake,
      announceRequest,
      notifyKeyListeners,
      notifyAllKeyListeners,
      refreshAttention,
    ]
  )

  // ── setActiveKey ──

  const setActiveKey = useCallback(
    (key: string | null) => {
      if (storeRef.current.activeKey === key) return
      storeRef.current.activeKey = key
      notifyActiveKeyListeners()
    },
    [notifyActiveKeyListeners]
  )

  const releaseActiveKey = useCallback(
    (key: string) => {
      if (storeRef.current.activeKey !== key) return
      storeRef.current.activeKey = null
      notifyActiveKeyListeners()
    },
    [notifyActiveKeyListeners]
  )

  // ── Store API (stable object — never recreated) ──

  const storeApi = useMemo<ConnectionStoreApi>(() => {
    return {
      getConnection(key: string) {
        return storeRef.current.connections.get(key)
      },
      getConnectPending(key: string) {
        return storeRef.current.connectPending.get(key)
      },
      getConnectError(key: string) {
        return storeRef.current.connectErrors.get(key)
      },
      getActiveKey() {
        return storeRef.current.activeKey
      },
      subscribeKey(key: string, cb: () => void) {
        const { keyListeners } = storeRef.current
        let set = keyListeners.get(key)
        if (!set) {
          set = new Set()
          keyListeners.set(key, set)
        }
        set.add(cb)
        return () => {
          set!.delete(cb)
          if (set!.size === 0) keyListeners.delete(key)
        }
      },
      subscribeActiveKey(cb: () => void) {
        storeRef.current.activeKeyListeners.add(cb)
        return () => {
          storeRef.current.activeKeyListeners.delete(cb)
        }
      },
      getAttention() {
        return storeRef.current.attention
      },
      subscribeAttention(cb: () => void) {
        const { attentionListeners } = storeRef.current
        attentionListeners.add(cb)
        return () => {
          attentionListeners.delete(cb)
        }
      },
    }
  }, [])

  const touchActivity = useCallback((contextKey: string) => {
    lastActivityRef.current.set(contextKey, Date.now())
  }, [])

  const registerOpenTabKeys = useCallback((keys: Set<string>) => {
    openTabKeysRef.current = keys
  }, [])

  const registerLiveSurfaceKeys = useCallback(
    (source: string, keys: Set<string>) => {
      if (keys.size === 0) extraLiveKeysRef.current.delete(source)
      else extraLiveKeysRef.current.set(source, keys)
    },
    []
  )

  const bindTranscriptView = useCallback(
    (contextKey: string, conversationId: number) => {
      // One entry per binder, released by its own handle only; while any
      // holds the conversation, the store keeps it (a view closing and
      // removing it must not take it from under another).
      const view = { conversationId }
      const views = transcriptViewsRef.current.get(contextKey) ?? []
      views.push(view)
      transcriptViewsRef.current.set(contextKey, views)
      const releaseHold = holdRuntimeSession(conversationId)
      // A connection already under the key loads its transcript for the
      // view now: a view can mount over a connection that is mid-turn, or
      // paused on a request, and no envelope may come to trigger the load.
      const connectionId =
        storeRef.current.connections.get(contextKey)?.connectionId
      if (connectionId) void agentIntake.bind(connectionId)
      return () => {
        // Idempotent: drops this binder's entry and hold, and only those.
        releaseHold()
        const current = transcriptViewsRef.current.get(contextKey)
        const at = current?.indexOf(view) ?? -1
        if (!current || at < 0) return
        current.splice(at, 1)
        if (current.length === 0) transcriptViewsRef.current.delete(contextKey)
      }
    },
    [agentIntake]
  )

  const clearAcpLoadError = useCallback(
    (contextKey: string) => {
      dispatch({ type: "CLEAR_ACP_LOAD_ERROR", contextKey })
      if (storeRef.current.connectErrors.get(contextKey)?.loadFailure) {
        setConnectError(contextKey, null)
      }
    },
    [dispatch, setConnectError]
  )

  /**
   * Land the deltas `contextKey`'s connection is coalescing, before an event
   * that renders against the transcript (or ends the turn) is handled.
   */
  const flushAgentDeltas = useCallback(
    (contextKey: string) => {
      const connectionId =
        storeRef.current.connections.get(contextKey)?.connectionId
      if (connectionId) agentIntake.flush(connectionId)
    },
    [agentIntake]
  )

  /**
   * Turn PROGRESS settles in-flight AIR retry incidents — codex's own
   * `completeRetryIncidentOnTurnProgress`: a reconnect warning is published
   * when the upstream drops, and the next byte of turn output is the proof it
   * came back. Without this the only settle points are a clean `end_turn` and
   * the next prompt, so a long turn that reconnected N times kept N permanent
   * strips docked under the composer (issue #496).
   *
   * Called per batch of turn output, so it reads the store and dispatches only
   * when something would actually change; the common case is a `some()` over an
   * empty array.
   */
  const settleRetryIncidentsOnProgress = useCallback(
    (contextKey: string) => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn || !hasActiveRetryIncident(conn.sessionFailures)) return
      dispatch({
        type: "SETTLE_SESSION_FAILURES",
        contextKey,
        scope: "retry_incidents",
      })
    },
    [dispatch]
  )

  /** Turn output after a Claude API retry notice means the retry went
   *  through: the banner goes. Reads first, so the hot path dispatches
   *  nothing while no banner is up. */
  const clearRetryBannerOnProgress = useCallback(
    (contextKey: string) => {
      if (!storeRef.current.connections.get(contextKey)?.claudeApiRetry) return
      dispatch({ type: "CLAUDE_API_RETRY", contextKey, retry: null })
    },
    [dispatch]
  )

  // What a turn's output says about the connection beyond the transcript it
  // lands in. An update to a call already shown (`callOnly`) clears the retry
  // banner but is no proof the model is answering again.
  const noteTurnProgress = useCallback(
    (connectionId: string, callOnly: boolean): void => {
      for (const [key, conn] of storeRef.current.connections) {
        if (conn.connectionId !== connectionId) continue
        if (!callOnly) settleRetryIncidentsOnProgress(key)
        clearRetryBannerOnProgress(key)
      }
    },
    [settleRetryIncidentsOnProgress, clearRetryBannerOnProgress]
  )

  // Ahead of every passive effect in the tree: a child's own effect may
  // already open a connection.
  useLayoutEffect(() => {
    agentIntake.setHost({
      conversationsOf: conversationsOfConnection,
      onRequestOpened: announceRequest,
      onProgress: noteTurnProgress,
      // The attention index reads the intake's open requests.
      onRequestsChanged: refreshAttention,
    })
  }, [
    agentIntake,
    announceRequest,
    conversationsOfConnection,
    noteTurnProgress,
    refreshAttention,
  ])

  const registerSessionFailureActions = useCallback(
    (contextKey: string, handler: (action: SessionFailureAction) => void) => {
      const handlers = sessionFailureActionsRef.current
      handlers.set(contextKey, handler)
      return () => {
        if (handlers.get(contextKey) === handler) handlers.delete(contextKey)
      }
    },
    []
  )

  /** The mounted view answering `connectionId`'s failure buttons, if any.
   *  Matched by connection rather than by the key a notification was raised
   *  under: one connection can feed several surfaces, and only the owner's
   *  view registers. */
  const sessionFailureHandlerFor = useCallback((connectionId: string) => {
    for (const [key, handler] of sessionFailureActionsRef.current) {
      if (
        storeRef.current.connections.get(key)?.connectionId === connectionId
      ) {
        return handler
      }
    }
    return null
  }, [])

  /** The button to the agent's settings, on a failure that asks for a sign-in:
   *  a custom agent has none there, only its variables. */
  const signInLabel = useCallback(
    (agentType: AgentType) =>
      isCustomAgentType(agentType)
        ? t("actions.openAgentsSettings")
        : tFailure("action.login"),
    [t, tFailure]
  )

  /**
   * A failure record's recovery buttons, for its notification. "Sign in" opens
   * the agent's settings page and works from anywhere, the alert list
   * included. "Retry" (re-send the last prompt) and "new session" need the
   * conversation view: offered only while one is registered, looked up again
   * at click time, and kept to the toast — later, in the list, they would act
   * on whatever the conversation has become since.
   */
  const sessionFailureNotifyActions = useCallback(
    (
      connectionId: string,
      agentType: AgentType,
      record: SessionFailureRecord
    ): NotifyAction[] => {
      const actions: NotifyAction[] = []
      for (const action of knownSessionFailureActions(record)) {
        if (action === "login") {
          actions.push({
            label: signInLabel(agentType),
            onClick: () => {
              openSettingsWindow("agents", { agentType }).catch((err) => {
                console.error("[AcpConnections] open agent settings:", err)
              })
            },
          })
        } else if (sessionFailureHandlerFor(connectionId)) {
          actions.push({
            label: tFailure(
              action === "retry" ? "action.retry" : "action.newSession"
            ),
            onClick: () => sessionFailureHandlerFor(connectionId)?.(action),
            toastOnly: true,
          })
        }
      }
      return actions
    },
    [sessionFailureHandlerFor, signInLabel, tFailure]
  )

  /**
   * Tell a failed turn once. claude and codex report one failure twice — their
   * typed AIR record, and codeg's `turn_failed_*` verdict on the same turn —
   * in either order; the two are shown as ONE toast and ONE alert: the typed
   * account's wording and buttons, the verdict's evidence behind the alert's
   * disclosure. A verdict after the typed account only adds that evidence to
   * the latest one's alert (the toast on screen already says it better); a
   * typed account after a lone verdict takes that verdict's notification over.
   * Any OTHER record — a second failure in the same turn, a session-level one
   * while idle — is its own notification, and revisions of a record update it.
   *
   * The toast-only buttons (re-send the prompt, open a new session) act on the
   * turn that failed, so they go inert once the next prompt starts — which
   * also takes the turn's toasts off the screen (see `retireTurnFailures`).
   */
  const notifyTurnFailure = useCallback(
    (connectionId: string, part: TurnFailurePart) => {
      const states = turnFailuresRef.current
      let state = states.get(connectionId)
      if (!state) {
        state = { keys: new Set(), typedKeys: new Map() }
        states.set(connectionId, state)
      }
      const newKey = () =>
        `acp-turn-failure:${connectionId}:${++turnFailureSerialRef.current}`

      if (part.kind === "verdict") {
        const typed = state.lastTyped
        if (typed) {
          state.verdict = {
            key: typed.key,
            evidence: part.evidence,
            paired: true,
          }
          notify({
            level: "error",
            ...typed,
            evidence: part.evidence,
            bellOnly: true,
          })
          return
        }
        const key = state.verdict?.key ?? newKey()
        state.verdict = { key, evidence: part.evidence, paired: false }
        state.keys.add(key)
        notify({
          level: "error",
          key,
          title: part.title,
          description: part.description,
          evidence: part.evidence,
          actions: part.actions,
        })
        return
      }

      let key = state.typedKeys.get(part.recordId)
      if (!key) {
        if (state.verdict && !state.verdict.paired) {
          key = state.verdict.key
          state.verdict.paired = true
        } else {
          key = newKey()
        }
      }
      state.typedKeys.set(part.recordId, key)
      state.keys.add(key)
      const turnKey = key
      const actions = part.actions.map((action) =>
        action.toastOnly
          ? {
              ...action,
              onClick: () => {
                if (
                  turnFailuresRef.current.get(connectionId)?.keys.has(turnKey)
                ) {
                  action.onClick()
                }
              },
            }
          : action
      )
      state.lastTyped = {
        key,
        title: part.title,
        description: part.description,
        actions,
      }
      notify({
        level: "error",
        key,
        title: part.title,
        description: part.description,
        evidence:
          state.verdict?.key === key ? state.verdict.evidence : undefined,
        actions,
      })
    },
    []
  )

  /** The turn is over for good — a new prompt, or the connection released:
   *  its failure toasts come off the screen (the alert list keeps them), and
   *  their toast-only buttons go inert with them. */
  const retireTurnFailures = useCallback((connectionId: string) => {
    const state = turnFailuresRef.current.get(connectionId)
    if (!state) return
    turnFailuresRef.current.delete(connectionId)
    for (const key of state.keys) dismissNotification(key)
  }, [])

  const resolveListenerReadyWaiters = useCallback(() => {
    if (listenerReadyWaitersRef.current.length === 0) return
    const waiters = listenerReadyWaitersRef.current
    listenerReadyWaitersRef.current = []
    for (const resolve of waiters) resolve()
  }, [])

  const waitForListenerReady = useCallback(async () => {
    if (listenerReadyRef.current) return
    await new Promise<void>((resolve) => {
      listenerReadyWaitersRef.current.push(resolve)
    })
  }, [])

  const bufferUnmappedEvent = useCallback((event: EventEnvelope) => {
    const connectionId = event.connection_id
    const buffered = pendingUnmappedEventsRef.current.get(connectionId) ?? []
    if (buffered.length >= MAX_BUFFERED_UNMAPPED_EVENTS_PER_CONNECTION) {
      buffered.shift()
    }
    buffered.push(event)
    pendingUnmappedEventsRef.current.set(connectionId, buffered)

    if (
      pendingUnmappedEventsRef.current.size > MAX_BUFFERED_UNMAPPED_CONNECTIONS
    ) {
      const oldest = pendingUnmappedEventsRef.current.keys().next().value
      if (oldest) {
        pendingUnmappedEventsRef.current.delete(oldest)
      }
    }
  }, [])

  const consumeBufferedEvents = useCallback(
    (connectionId: string): EventEnvelope[] => {
      const buffered = pendingUnmappedEventsRef.current.get(connectionId)
      if (!buffered || buffered.length === 0) return []
      pendingUnmappedEventsRef.current.delete(connectionId)
      return buffered
    },
    []
  )

  // connectionId → what each surface still hydrating it has missed.
  //
  // A desktop surface that backfills from a snapshot routes the connection
  // only once the snapshot is in (`attachToLive`, `attachDelegationChild`
  // with `hydrate`), so whatever arrives in between must be kept for it. The
  // unmapped buffer does that only while NO surface routes the connection;
  // when another one already does — a tab on a sub-agent's own conversation
  // while its delegation re-attaches, a second tile on one conversation — the
  // firehose hands the event to that surface alone, and a permission raised in
  // the window would never reach this one. So each hydrating attach records
  // those deliveries itself (one list per attach: concurrent attaches of a
  // connection never drain each other) and replays them as echoes once routed
  // (`applyHydrationBacklog`).
  const hydrationEchoesRef = useRef(new Map<string, Set<EventEnvelope[]>>())

  const beginHydrationEchoes = useCallback(
    (contextKey: string, connectionId: string) => {
      cancelHydrationEchoes(contextKey)
      const echoes: EventEnvelope[] = []
      let cancelled = false
      let cancelSnapshot = () => {}
      // Settle the frontend wait when its surface goes away, even if native
      // IPC never answers. Otherwise the suspended async function still owns
      // the old Provider's store/dispatch after its buffers have been cleared.
      const cancelledSnapshot = new Promise<null>((resolve) => {
        cancelSnapshot = () => resolve(null)
      })
      const lists =
        hydrationEchoesRef.current.get(connectionId) ??
        new Set<EventEnvelope[]>()
      lists.add(echoes)
      hydrationEchoesRef.current.set(connectionId, lists)
      const stop = () => {
        lists.delete(echoes)
        if (
          lists.size === 0 &&
          hydrationEchoesRef.current.get(connectionId) === lists
        ) {
          hydrationEchoesRef.current.delete(connectionId)
        }
        if (hydrationEchoOwnersRef.current.get(contextKey)?.cancel === cancel) {
          hydrationEchoOwnersRef.current.delete(contextKey)
        }
      }
      const cancel = () => {
        cancelled = true
        stop()
        echoes.length = 0
        cancelSnapshot()
      }
      hydrationEchoOwnersRef.current.set(contextKey, { connectionId, cancel })
      return {
        echoes,
        /** Successful snapshots keep the backlog for replay after stopping. */
        stop,
        cancelledSnapshot,
        get cancelled() {
          return cancelled
        },
      }
    },
    [cancelHydrationEchoes]
  )

  /**
   * Say so when the agent settled a config-option pick somewhere else.
   *
   * `session/set_config_option` is advisory: the agent answers with the option
   * list it adopted and codeg renders that verbatim, so a refused or downgraded
   * pick reads as the selector springing back for no reason. pi does this for a
   * model whose reasoning it can't honour; grok does it for a model switch
   * mid-conversation.
   *
   * The request/answer correlation is the backend's (`ConfigOptionRejected`) —
   * `acpSetConfigOption` resolves as soon as the command is queued, and the
   * resulting option list arrives as a broadcast indistinguishable from an
   * unsolicited update. This side only renders the verdict.
   *
   * Reporting only — the saved preference deliberately keeps the ATTEMPTED value.
   * A rejection is often about this session rather than the pick itself (grok's
   * mid-conversation switch succeeds in a fresh one).
   */
  const reportConfigOptionVerdict = useCallback(
    (
      connectionKey: string,
      agentType: AgentType | undefined,
      rejection: {
        config_id: string
        option_name: string
        requested: string
        actual: string
        requested_value?: string
        actual_value?: string
      }
    ) => {
      // The composer's dropdown is localised, so this notice has to name the
      // same things the user was looking at — otherwise an English selector
      // produces a Chinese "your pick was adjusted" toast. The event carries
      // the raw ids beside the labels precisely so this lookup is possible;
      // the labels remain the fallback for any id we do not own.
      const option = localizeConfigOptionLabel(
        agentType,
        rejection.config_id,
        rejection.option_name,
        vocabularyT
      )
      const value = (id: string | undefined, fallback: string) =>
        localizeConfigValueLabel(
          agentType,
          rejection.config_id,
          id,
          fallback,
          vocabularyT
        )
      notify({
        level: "warning",
        key: `acp-config-adjusted:${connectionKey}:${rejection.config_id}`,
        title: t("configOptionAdjusted", {
          agent: agentType ? getAgentLabel(agentType) : "",
          option,
          requested: value(rejection.requested_value, rejection.requested),
          actual: value(rejection.actual_value, rejection.actual),
        }),
      })
    },
    [t, vocabularyT]
  )

  // Localize a backend `error` by its stable `code`. Both the live event and a
  // snapshot's `last_error` go through here, so a client that attached after
  // the fact reads the same sentence one that watched it live did. Unknown
  // codes fall back to the raw message so a useful trace is never swallowed.
  const localizeBackendError = useCallback(
    (
      code: string | null | undefined,
      message: string,
      agentLabel: string,
      agentType: AgentType | null
    ): string => {
      // Codeg has no sign-in to run for one: its texts send nobody to the
      // settings for it.
      const custom = agentType !== null && isCustomAgentType(agentType)
      switch (code) {
        case "initialize_timeout":
          return t("backendErrors.initializeTimeout", {
            agent: agentLabel,
          })
        case "mcp_rejected_by_agent":
          return t("backendErrors.mcpRejectedByAgent", {
            agent: agentLabel,
            message,
          })
        // The agent refused to OPEN a session for want of a credential.
        // Deliberately drops the agent's own wording: cursor-agent's
        // says to run `agent login`, which is not a command that exists
        // (the binary is `cursor-agent`, and codeg's managed copy is not
        // on PATH) — so echoing it sends the user somewhere they cannot
        // go. The agent's settings panel is where the real command, and
        // the API-key alternative, live. The raw refusal is not lost —
        // it is still `message` — so an agent whose text turns out to
        // be worth showing can be surfaced here without a backend change.
        case "agent_auth_required":
          return t(
            custom
              ? "backendErrors.agentAuthRequiredCustom"
              : "backendErrors.agentAuthRequired",
            { agent: agentLabel }
          )
        case "agent_runtime_outdated":
          return t("backendErrors.agentRuntimeOutdated", {
            agent: agentLabel,
          })
        // The agent's own configuration put the session on something else
        // than the connection it was started for; the message says what.
        case "source_not_in_effect":
          return t("backendErrors.sourceNotInEffect", {
            agent: agentLabel,
          })
        // The agent could not list its models, so no message could run.
        case "no_model_listed":
          return t("backendErrors.noModelListed", { agent: agentLabel })
        // Cursor refused to open a session in a folder it does not trust.
        // The folder rides in the backend's message, after a fixed prefix.
        case "cursor_workspace_trust_required":
          return t("backendErrors.cursorWorkspaceTrustRequired", {
            agent: agentLabel,
            path: cursorUntrustedFolder(message) ?? message,
          })
        // The user answered "Don't trust" to the folder's trust question:
        // the agent was not started. The folder rides in the message.
        case "workspace_trust_declined":
          return t("backendErrors.workspaceTrustDeclined", {
            agent: agentLabel,
            path: declinedTrustFolder(message) ?? message,
          })
        case "sdk_not_installed":
          return t("blocked.sdkMissing", { agent: agentLabel })
        case "platform_not_supported":
          return t("blocked.unavailable", { agent: agentLabel })
        case "process_exited":
          return t("backendErrors.processExited", { agent: agentLabel })
        case "spawn_failed":
          return t("backendErrors.spawnFailed", {
            agent: agentLabel,
            message,
          })
        case "download_failed":
          return t("backendErrors.downloadFailed", {
            agent: agentLabel,
            message,
          })
        case "turn_failed_refusal":
          return t("backendErrors.turnFailedRefusal", {
            agent: agentLabel,
          })
        case "turn_failed_max_tokens":
          return t("backendErrors.turnFailedMaxTokens", {
            agent: agentLabel,
          })
        case "turn_failed_context_full":
          return t("backendErrors.turnFailedContextFull", {
            agent: agentLabel,
          })
        case "turn_failed_max_turn_requests":
          return t("backendErrors.turnFailedMaxTurnRequests", {
            agent: agentLabel,
          })
        case "turn_failed_unknown":
          return t("backendErrors.turnFailedUnknown", {
            agent: agentLabel,
          })
        // The agent refused the prompt with ACP's `authRequired` instead
        // of running it. The connection is deliberately kept alive, so
        // this reads as "sign in and send it again", not as a crash. Its
        // notification carries a Sign in button that opens agent settings
        // (older claude/codex adapters also publish an `access` failure
        // record with the same button; the two are told as one).
        case "turn_failed_auth_required":
          return t(
            custom
              ? "backendErrors.turnFailedAuthRequiredCustom"
              : "backendErrors.turnFailedAuthRequired",
            { agent: agentLabel }
          )
        case "turn_failed_empty":
          return t("backendErrors.turnFailedEmpty", {
            agent: agentLabel,
          })
        // The agent did emit something, but the backend couldn't parse
        // it — points at an agent/protocol version mismatch rather than
        // at the agent's configuration.
        case "turn_failed_empty_protocol":
          return t("backendErrors.turnFailedEmptyProtocol", {
            agent: agentLabel,
          })
        // Only metadata (plan / mode / usage) arrived. Reported as an
        // observation, NOT as "this turn was fine" — a real failure can
        // follow a plan or usage update.
        case "turn_failed_empty_metadata":
          return t("backendErrors.turnFailedEmptyMetadata", {
            agent: agentLabel,
          })
        case "grok_model_switch_incompatible_agent":
          return t("backendErrors.grokModelSwitchIncompatibleAgent", {
            agent: agentLabel,
          })
        // Verdicts on a selector change or a goal action (toasts — see
        // `routeAcpError`); the backend's own reason rides as the detail.
        case "set_mode_failed":
          return t("backendErrors.setModeFailed", { agent: agentLabel })
        case "set_config_option_failed":
          return t("backendErrors.setConfigOptionFailed", {
            agent: agentLabel,
          })
        case "goal_control_failed":
          return t("backendErrors.goalControlFailed", { agent: agentLabel })
        case "image_dropped":
          return t("backendErrors.imageDropped", { agent: agentLabel })
        // `session/load` failed in a way codeg could not classify, so the
        // backend started a NEW session to keep the conversation usable —
        // without the context the agent had before.
        case "session_load_fallback":
          return t("backendErrors.sessionLoadFallback", { agent: agentLabel })
        default:
          return message
      }
    },
    [t]
  )

  /**
   * Route + localize one backend error (see `routeAcpError`):
   *
   * - `text` — the one localized line (the notification's title, and the
   *   session's `error` for the connection-status popover);
   * - `reason` — the raw backend message, for codes whose localized line leaves
   *   it out: the notification's second line;
   * - `evidence` — the backend's diagnostic evidence (agent stderr tail,
   *   unparsed-update counts; already redacted and bounded there, and
   *   whitespace-only collapses to nothing): machine output, so it is kept for
   *   the alert list's disclosure and never put in a toast.
   */
  const presentBackendError = useCallback(
    (
      code: string | null | undefined,
      message: string,
      details: string | null | undefined,
      agentLabel: string,
      agentType: AgentType | null
    ) => {
      const route = routeAcpError(code)
      const text = localizeBackendError(code, message, agentLabel, agentType)
      const raw = message.trim()
      return {
        route,
        text,
        reason: route.rawAsDetail && raw && raw !== text ? raw : undefined,
        evidence: details?.trim() || undefined,
      }
    },
    [localizeBackendError]
  )

  /**
   * The load-error banner of a session the agent would not open: its line,
   * localized via the stable `code` ("resource_not_found" — JSON-RPC -32002 —
   * plus "session_unavailable" and "session_archived", both matched on the
   * wire message, and "session_busy", read from codex-acp's typed error reason
   * or matched on Kimi Code's session-lock message), and the command that
   * undoes it. An unknown code shows the raw agent message, so a future one
   * still surfaces something intelligible rather than getting swallowed.
   */
  const presentLoadFailure = useCallback(
    (
      code: string,
      message: string,
      sessionId: string | undefined,
      agentType: AgentType
    ): { message: string; command: string | null } => {
      const agent = getAgentLabel(agentType)
      // The one command that undoes `codex archive`, or null when there is
      // nothing runnable to offer. Derived once, outside the message, so
      // the banner can hand the user the exact string to paste instead of
      // relying on them transcribing a UUID out of prose that a one-line
      // strip may well have ellipsed away.
      //
      // The id is the session the load failed for, not one read out of the
      // raw RPC body: exact by construction, while the body only spells it
      // out by convention and re-parsing it would drift the moment codex
      // rewords the error.
      //
      // The classification is matched on the wire message, so it is not
      // codex-exclusive by construction. Only name the codex command when
      // codex is actually the agent — telling anyone else to run it would
      // be worse than saying nothing. They fall back to the agent's own
      // text, which already carries whatever recovery it wants to offer.
      //
      // The id is also shape-checked before it goes into the string. This
      // is a command we are inviting the user to paste into a shell, so it
      // must not be able to carry anything but a session id — one holding a
      // space and a second word would become a second command. Codex rollout
      // ids are UUIDs; anything else falls back to the raw message rather
      // than composing a line we can't vouch for.
      const command =
        code === "session_archived" &&
        agentType === "codex" &&
        sessionId !== undefined &&
        SESSION_UUID.test(sessionId)
          ? `codex unarchive ${sessionId}`
          : null
      const text = (() => {
        switch (code) {
          case "resource_not_found":
            return t("backendErrors.sessionLoadResourceNotFound", { agent })
          case "session_unavailable":
            return t("backendErrors.sessionLoadUnavailable", { agent })
          // Unlike its neighbours this one is temporary and self-clearing,
          // so the message says what holds the session rather than what
          // went wrong, and what frees it. Two things can hold it: another
          // Codex client with the same session open (the app, the CLI or an
          // IDE extension), where freeing it can take quitting that client
          // because closing its tab does not always unload the thread; or
          // a fork codeg just made from it, which closes the parent and
          // leaves codex to unload it about a minute later. For Kimi Code
          // the holder is another Kimi process on the same home (its CLI,
          // `kimi web`, another codeg), which lets go 3 s after it goes
          // idle; the same advice holds.
          case "session_busy":
            return t("backendErrors.sessionLoadBusy", { agent })
          // codex keeps a conversation on the model provider it started
          // with. codeg's own Codex settings move the provider between the
          // ChatGPT login and a custom endpoint, so this is what reopening
          // an older conversation after such a switch meets. The fix is to
          // switch back, so the message says that, and quotes codex's
          // sentence, which names both providers.
          case "provider_mismatch":
            return t("backendErrors.sessionLoadProviderMismatch", {
              agent,
              detail: message,
            })
          // codex-acp 2.16 reopens a thread with the permissions codex
          // stored for it, and refuses one that none of the modes it offers
          // now represents (a managed requirement removed that mode). A
          // sandbox mode set in Codex's settings is passed up front and
          // wins over the stored permissions, so the message points there.
          case "permissions_mismatch":
            return t("backendErrors.sessionLoadPermissionsMismatch", { agent })
          // Kimi Code 2.12 opens a session only in the folder it was made
          // in. Its sentence names that folder, and what to do when the
          // folder was moved.
          case "session_other_folder":
            return t("backendErrors.sessionLoadOtherFolder", {
              agent,
              detail: message,
            })
          case "session_archived":
            return command
              ? t("backendErrors.sessionArchived", { agent, command })
              : message
          default:
            return message
        }
      })()
      return { message: text, command }
    },
    [t]
  )

  /** Tell the person that an agent has finished. */
  const notifyTurnComplete = useCallback(
    (contextKey: string, agentType: AgentType) => {
      void notifyDesktop(
        "turn_complete",
        sessionNotification(contextKey, {
          body: t("notificationTurnComplete", {
            agent: getAgentLabel(agentType),
          }),
        })
      )
      void requestWindowAttention("turn_complete")
    },
    [sessionNotification, t]
  )

  const handleMappedEvent = useCallback(
    (
      contextKey: string,
      e: EventEnvelope,
      /**
       * True when this envelope was ALREADY delivered to another surface in
       * this same fan-out (one backend connection can be routed to several
       * contextKeys — see `reverseMapRef`). Store effects still run per
       * surface: each has its own ConnectionState. Effects that belong to the
       * ENVELOPE rather than to a surface — the notification sound, OS
       * notifications, toasts — must fire exactly once, or a tab and the
       * work-task transcript viewer on one session would double every ping.
       */
      echo = false
    ) => {
      // One-shot effects are off for an echo, and equally for REPLAYED
      // history (a reconnect catching up on a gap — see `onReplay`): the store
      // still has to catch up, but a toast for a notice from ten minutes ago
      // is noise, and it already fired once if this client was watching.
      const quiet = echo || envelopeEffectsMutedRef.current > 0
      // Audible cue for the events the user opted into (Settings → General →
      // notification sounds). One call for the whole catalogue rather than a
      // line per case: the mapping — including which events are cues at all —
      // lives in `soundEventIdForEnvelope`, alongside the preference schema it
      // mirrors. Off unless configured, and self-throttling, so this is a
      // cheap no-op on the hot path.
      // A request's cue plays where it is announced (`notifyRequestOpened`,
      // off the transcript's `request.open`).
      if (!quiet) playEventSound(e)
      switch (e.type) {
        case "status_changed":
          flushAgentDeltas(contextKey)
          if (e.status === "prompting") {
            // A new turn: the last one's failures are behind the user now,
            // and if this one fails, that is a new notification.
            const turnConn = storeRef.current.connections.get(contextKey)
            retireTurnFailures(turnConn?.connectionId ?? contextKey)
          }
          dispatch({ type: "STATUS_CHANGED", contextKey, status: e.status })
          break
        case "feedback_submitted": {
          // Native inputs are user messages. Some adapters acknowledge them
          // at turn end; a pull note is only ever displayed as a note.
          if (e.item.status !== "delivered" && e.item.status !== "sent") break
          flushAgentDeltas(contextKey)
          dispatch({
            type: "STEERING_MESSAGE",
            contextKey,
            id: e.item.id,
            text: e.item.text,
            createdAt: e.item.created_at,
            // Present only when the draft carried attachments. Widened through
            // the same mapping a `user_message` echo uses, so one message
            // renders identically whichever of the two routes it arrives by.
            blocks: e.item.blocks
              ? contentBlocksFromUserMessage(e.item.blocks)
              : null,
          })
          break
        }
        case "tool_approval":
          // The chip is drawn from the connection's approval map, not the
          // transcript, so this needs no streaming flush.
          dispatch({
            type: "TOOL_APPROVAL",
            contextKey,
            approval: e.approval,
          })
          break
        case "ask_delegate":
          dispatch({
            type: "SET_ASK_DELEGATE",
            contextKey,
            askDelegate: e.delegate ?? null,
          })
          break
        case "background_activity": {
          // Out-of-turn transcript activity from the backend watcher: async
          // task completions, the agent's continued work after them, cron//
          // loop turns. The content itself reaches the transcript on
          // `agent://event`; two consumers remain here:
          // 1. the outstanding mirror, which gates the teardowns (nothing
          //    renders the count);
          dispatch({
            type: "SET_BACKGROUND_OUTSTANDING",
            contextKey,
            outstanding: e.outstanding,
            tasks:
              e.outstanding_tasks && e.outstanding_tasks.length > 0
                ? e.outstanding_tasks
                : EMPTY_BACKGROUND_TASKS,
          })
          // 2. ONE OS notification for the whole batch (matches the permission
          //    notification's shape; the window-state gate and the user's
          //    per-event switch live inside `notifyDesktop`).
          //
          //    Deliberately not one per task: a fan-out of sub-agents settles
          //    together, and the loop this replaced turned that into N banners
          //    the user had to dismiss one by one. Only the single-task case
          //    still carries the agent's own summary — a count says everything
          //    a batch notification usefully can.
          //
          //    An interim notification is no task's end (the sub-agent will
          //    notify again), so it announces nothing.
          const finished = (e.settled ?? []).filter((s) => !s.interim)
          if (e.settled && e.settled.length > 0) {
            if (!quiet && finished.length > 0) {
              const nc = storeRef.current.connections.get(contextKey)
              const agentLabel = nc ? getAgentLabel(nc.agentType) : "Agent"
              const count = finished.length
              const many = tChat("backgroundTasks.notifySettledMany", {
                agent: agentLabel,
                count,
              })
              const single = finished[0]
              void notifyDesktop(
                "background_task",
                sessionNotification(contextKey, {
                  body:
                    count === 1
                      ? `${agentLabel}: ${
                          single.summary ??
                          tChat("backgroundTasks.settledFallback", {
                            status: single.status,
                          })
                        }`
                      : many,
                  // A summary is the sub-agent's own prose; the count form
                  // names nothing and is safe to reuse as the redacted body.
                  redactedBody:
                    count === 1
                      ? tChat("backgroundTasks.notifySettledOne", {
                          agent: agentLabel,
                        })
                      : many,
                })
              )
              void requestWindowAttention("background_task")
            }
          }
          break
        }
        case "session_started":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "SESSION_STARTED",
            contextKey,
            sessionId: e.session_id,
          })
          // The id that turns a later reconnect into a RESUME. It reaches us
          // only here, and only the store entry holds it — which is precisely
          // what a backend GC / idle sweep removes.
          rememberResolvedIdentity(contextKey, { sessionId: e.session_id })
          break
        case "conversation_linked":
          // Backend just bound (or reaffirmed) the connection's DB conversation
          // row. Phase 3a frontend pre-creates rows for new-tab sends so this
          // event is mostly a confirmation; we log it for visibility. Phase 3b
          // will use this to drive UI mapping when the frontend stops creating
          // rows itself.
          console.log("[acp-context] conversation_linked", {
            contextKey,
            connectionId: e.connection_id,
            conversationId: e.conversation_id,
            folderId: e.folder_id,
          })
          // Same reason as session_started: a reconnect needs the conversation
          // id to be able to attach as a viewer to a surviving owner.
          if (e.conversation_id > 0) {
            rememberResolvedIdentity(contextKey, {
              conversationId: e.conversation_id,
            })
          }
          break
        case "session_modes": {
          flushAgentDeltas(contextKey)
          // Preferences are applied on the backend during connect (see
          // `getSavedPrefsForConnect` + `acp_connect`), so `e.modes` already
          // carries the user's preferred `current_mode_id` — no client-side
          // override or sync-back needed.
          dispatch({
            type: "SESSION_MODES",
            contextKey,
            modes: e.modes,
          })
          break
        }
        case "session_config_options": {
          flushAgentDeltas(contextKey)
          // Same as `session_modes`: backend already merged saved prefs
          // into `current_value` before emitting.
          dispatch({
            type: "SESSION_CONFIG_OPTIONS",
            contextKey,
            configOptions: e.config_options,
          })
          const cfgConn = storeRef.current.connections.get(contextKey)
          if (cfgConn) {
            // This is the only place a model's DISPLAY name and its id are seen
            // together. Transcripts record the id alone, so without capturing
            // the pair here an agent with opaque ids (qoder's `qfmodel`) can
            // never label its own history. The agent comes off the connection,
            // not off whatever is selected in the UI — the settings panels'
            // probe snapshots lag an agent switch by a debounce and would
            // file the labels under the wrong one.
            rememberModelLabels(cfgConn.agentType, e.config_options)
          }
          break
        }
        case "config_option_rejected": {
          // Arrives immediately before the `session_config_options` carrying the
          // value the agent actually adopted, so the notice and the selector
          // settle together.
          if (!quiet) {
            const rejectedConn = storeRef.current.connections.get(contextKey)
            reportConfigOptionVerdict(
              rejectedConn?.connectionId ?? contextKey,
              rejectedConn?.agentType,
              e
            )
          }
          break
        }
        case "session_config_stale": {
          flushAgentDeltas(contextKey)
          dispatch({
            type: "CONFIG_STALE_CHANGED",
            contextKey,
            stale: e.stale,
            kind: e.kind,
          })
          break
        }
        case "selectors_ready": {
          flushAgentDeltas(contextKey)
          dispatch({
            type: "SELECTORS_READY",
            contextKey,
          })
          const rdyConn = storeRef.current.connections.get(contextKey)
          if (rdyConn) {
            // Also covers the replay path, where the options were restored onto
            // the connection without a fresh `session_config_options` event.
            rememberModelLabels(rdyConn.agentType, rdyConn.configOptions)
          }
          break
        }
        case "prompt_capabilities":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "PROMPT_CAPABILITIES",
            contextKey,
            promptCapabilities: e.prompt_capabilities,
          })
          break
        case "fork_supported":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "FORK_SUPPORTED",
            contextKey,
            supported: e.supported,
          })
          break
        case "usage_limits_report":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "USAGE_LIMITS_REPORT",
            contextKey,
            reportId: e.report_id,
          })
          break
        case "rewind_supported":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "REWIND_SUPPORTED",
            contextKey,
            supported: e.supported,
            files: e.files ?? false,
          })
          break
        case "mode_changed":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "MODE_CHANGED",
            contextKey,
            modeId: e.mode_id,
          })
          break
        case "composer_mode_changed":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "COMPOSER_MODE_CHANGED",
            contextKey,
            modeId: e.mode_id ?? null,
          })
          break
        case "session_failure": {
          // JetBrains AIR typed session failure upsert — merged monotonically
          // by id+revision (stale/replayed records are dropped in the
          // reducer); resolution is inferred at turn/prompt boundaries
          // (STATUS_CHANGED). How it is shown depends on what it is (see
          // `sessionFailureNotice`): a retry incident is progress, drawn live
          // under the composer by `SessionFailureBanner`; an advisory or a
          // terminal failure is news, told once as a notification.
          const failureConn = storeRef.current.connections.get(contextKey)
          const stored = failureConn?.sessionFailures.find(
            (f) => f.id === e.record.id
          )
          dispatch({
            type: "SESSION_FAILURE",
            contextKey,
            record: e.record,
          })
          const noticeKind = sessionFailureNotice(stored, e.record)
          // A turn that failed closes on the adapter's own account of it — the
          // record's title, which its transcript keeps too — as the failure
          // line (see `TURN_FAILED`). Store state, so even when `quiet`.
          if (noticeKind === "terminal") {
            // Text still queued for the next streaming flush belongs to the
            // reply this line closes, so it lands first.
            flushAgentDeltas(contextKey)
            const own = e.record.title.trim()
            dispatch({
              type: "TURN_FAILED",
              contextKey,
              message:
                own ||
                tFailure(sessionFailureCategoryLabelKey(e.record.category)),
              fromAgent: own.length > 0,
              limit: e.record.category === "limit",
              failedAt: Date.now(),
            })
          }
          if (quiet || !failureConn) break
          if (noticeKind === null) break
          const connKey = failureConn.connectionId
          // Adapter-authored English, shown verbatim like a notice's text —
          // first line as the headline, the rest (a passed-through upstream
          // body, the record's details) below it. A blank title falls back to
          // the localized category.
          const headline = splitHeadline(e.record.title, e.record.details)
          const title = t("noticeTitle", {
            agent: getAgentLabel(failureConn.agentType),
            title:
              headline?.title ??
              tFailure(sessionFailureCategoryLabelKey(e.record.category)),
          })
          const description = headline
            ? headline.description
            : e.record.details?.trim() || undefined
          if (noticeKind === "advisory") {
            notify({
              level: "warning",
              key: `acp-failure:${connKey}:${e.record.id}`,
              title,
              description,
            })
            break
          }
          notifyTurnFailure(connKey, {
            kind: "typed",
            recordId: e.record.id,
            title,
            description,
            // A viewer watches the session; recovering it is the owner's call.
            actions: failureConn.isViewer
              ? []
              : sessionFailureNotifyActions(
                  connKey,
                  failureConn.agentType,
                  e.record
                ),
          })
          break
        }
        case "session_notice": {
          // ACP Session Notice — fire-and-forget advisory text: a
          // notification (see `lib/notify`), never also a strip under the
          // composer, which used to put the same sentence on screen twice.
          // Nothing is stored — a notice has no lifecycle to track — and
          // notices that only restate a compaction are dropped: the
          // transcript's compaction card already says it (see
          // `lib/session-notices`).
          //
          // The text is adapter-authored English and is shown verbatim, the
          // same way `SessionFailureRecord.title` already is — localizing it
          // is not possible without re-authoring every adapter's vocabulary.
          // The agent's name leads the title, so a notice raised by a session
          // in another tab still says where it came from.
          if (quiet) break
          const nc = storeRef.current.connections.get(contextKey)
          const notice = presentSessionNotice(
            nc?.connectionId ?? contextKey,
            e.notice
          )
          if (!notice) break
          notify({
            level: notice.level,
            key: notice.id,
            title: nc
              ? t("noticeTitle", {
                  agent: getAgentLabel(nc.agentType),
                  title: notice.title,
                })
              : notice.title,
            description: notice.description,
          })
          break
        }
        case "delegation_started":
          // Ahead of the delegation subscribers, which attach the child.
          rememberDelegationChild(e)
          break
        case "delegation_child_running":
          // Rides the PARENT's stream, for every delegation (the card events
          // skip one with no card). It keeps the parent's busy signal current:
          // ending the parent cancels every sub-agent it still has running.
          dispatch({
            type: "DELEGATION_RUNNING",
            contextKey,
            childConnectionId: e.child_connection_id,
            running: e.running,
          })
          break
        case "async_task": {
          // JetBrains AIR async-task delta (claude only) — Claude's background
          // shells / workflows / monitors. Merged into the connection's task
          // table; the live rows render in the "N running" list above the
          // composer (`LiveRunsChip`).
          dispatch({
            type: "ASYNC_TASK",
            contextKey,
            delta: e.delta,
          })
          break
        }
        case "turn_retrying": {
          // codex-acp #289: a retryable turn error keeps the turn alive (codex
          // auto-retries). Shows the retry banner — codex doesn't report
          // attempt/limit/delay, so those stay null; the banner clears as soon
          // as turn output resumes (`clearRetryBannerOnProgress`).
          //
          // An agent may report the counters and NO error text, so an empty
          // `message` normalizes to null rather than painting the banner with a
          // blank error slot. `?? null` (not `||`) keeps a genuine attempt 0 /
          // 0ms delay from collapsing to "unknown".
          //
          // Flush FIRST, so the reply text before the retry is on screen before
          // its banner.
          flushAgentDeltas(contextKey)
          const retryConn = storeRef.current.connections.get(contextKey)
          dispatch({
            type: "CLAUDE_API_RETRY",
            contextKey,
            retry: {
              sessionId: retryConn?.sessionId ?? "",
              attempt: e.attempt ?? null,
              maxRetries: e.max_retries ?? null,
              error: e.message || null,
              errorStatus: e.error_status ?? null,
              retryDelayMs: e.retry_delay_ms ?? null,
              reportsError: e.message.trim().length > 0,
            },
          })
          break
        }
        case "turn_complete": {
          flushAgentDeltas(contextKey)
          // AIR retry warnings settle only at a CLEAN turn end, mirroring the
          // backend's `apply_event`. A failed turn's terminal failure rides
          // the prompt response and was emitted as a `session_failure` event
          // just before this one (same-id higher-revision error escalation),
          // so settling here can no longer paint an unrecovered incident as
          // recovered; any other exit (cancelled/empty/refusal) keeps the
          // warnings active until the next prompt's settle-all.
          //
          // Incidents that recovered MID-turn are already gone (see
          // `settleRetryIncidentsOnProgress`); this boundary catches the ones
          // still in flight at the end, plus the category-"unknown" notices
          // that progress deliberately skips.
          if (e.stop_reason === "end_turn") {
            dispatch({
              type: "SETTLE_SESSION_FAILURES",
              contextKey,
              scope: "warnings",
            })
          }
          dispatch({
            type: "STATUS_CHANGED",
            contextKey,
            status: "connected",
            stopReason: e.stop_reason,
          })
          // Send OS notification when the window state allows it — saying
          // how the turn actually ended. Every failed exit the backend
          // diagnoses has already sent its own `error` notification (the
          // error is raised just before this event), and "finished
          // responding" right behind it was only ever kept off screen by the
          // notifier's 400ms global gap; a cancelled turn is one the user
          // stopped, from this window. A failure with no `error` event comes
          // with this one (`failure`).
          {
            const failure = e.failure
            const nc =
              quiet || (e.stop_reason !== "end_turn" && !failure)
                ? null
                : storeRef.current.connections.get(contextKey)
            if (nc) {
              const agentLabel = getAgentLabel(nc.agentType)
              if (failure) {
                void notifyDesktop(
                  "error",
                  sessionNotification(contextKey, {
                    body: t("notificationError", {
                      agent: agentLabel,
                      message: failure,
                    }),
                    redactedBody: t("notificationErrorRedacted", {
                      agent: agentLabel,
                    }),
                  })
                )
                void requestWindowAttention("error")
              } else if (!e.agents_at_work) {
                notifyTurnComplete(contextKey, nc.agentType)
              }
            }
          }
          break
        }
        case "background_work_ended": {
          // What `agents_at_work` held back above.
          const nc = quiet ? null : storeRef.current.connections.get(contextKey)
          if (nc) notifyTurnComplete(contextKey, nc.agentType)
          break
        }
        case "error": {
          flushAgentDeltas(contextKey)
          const nc = storeRef.current.connections.get(contextKey)
          const agentLabel = nc
            ? getAgentLabel(nc.agentType)
            : (e.agent_type as string)
          const { route, text, reason, evidence } = presentBackendError(
            e.code,
            e.message,
            e.details,
            agentLabel,
            nc?.agentType ?? null
          )

          // A verdict that the turn FAILED, or a prompt the agent rejected (no
          // code: the message is the agent's own), closes the turn with the
          // failure line (see `TURN_FAILED`). Store state, so even when
          // `quiet`; outside a turn the reducer ignores it.
          if (isFailedTurnVerdict(e.code)) {
            dispatch({
              type: "TURN_FAILED",
              contextKey,
              message: text,
              fromAgent: false,
            })
          } else if (!e.code) {
            dispatch({
              type: "TURN_FAILED",
              contextKey,
              message: rejectedPromptText(e.message),
              fromAgent: true,
            })
          }

          // A refused pick shows since it was made. Most agents say nothing
          // of the options then, as they are what they were.
          if (e.code === "set_config_option_failed") {
            dispatch({ type: "CONFIG_OPTIONS_RESTORED", contextKey })
          }

          // Already shown by a transcript card (a failed compaction): the
          // event exists for the chat-channel bridges and the pet, not for us.
          if (route.kind === "transcript") break

          if (route.kind === "session") {
            // The session's state went wrong, so this is also its current
            // error until the next prompt (the connection-status popover) —
            // always the one localized line.
            dispatch({
              type: "ERROR",
              contextKey,
              message: text,
              level: route.level,
              code: e.code,
            })
          }
          // OS notification: only for a session that broke, and message-only —
          // notification centers persist their payload outside the app, so
          // agent output must not be forwarded there. The message can still
          // quote agent stderr for codes we don't recognize, which is what the
          // redacted variant drops.
          if (nc && !quiet && acpErrorNotifiesDesktop(route)) {
            void notifyDesktop(
              "error",
              sessionNotification(contextKey, {
                body: t("notificationError", {
                  agent: agentLabel,
                  message: text,
                }),
                redactedBody: t("notificationErrorRedacted", {
                  agent: agentLabel,
                }),
              })
            )
            void requestWindowAttention("error")
          }
          if (quiet) break
          const connKey = nc?.connectionId ?? contextKey
          if (isTurnFailureCode(e.code)) {
            // The same failed turn the adapter may also report as a typed
            // record — told once, together (see `notifyTurnFailure`).
            //
            // A refusal for credentials gets a Sign in button of its own:
            // claude-agent-acp 0.82.0 and codex-acp 2.0.0 stopped publishing
            // the AIR `access` record that used to carry it, and answer with
            // ACP's `authRequired` alone — which is all any non-AIR agent
            // ever sent. If an older adapter still sends the record, its
            // typed account (same button) takes this notification over.
            const signInAgentType = nc?.agentType
            notifyTurnFailure(connKey, {
              kind: "verdict",
              title: text,
              description: reason,
              evidence,
              actions:
                e.code === "turn_failed_auth_required" && signInAgentType
                  ? [
                      {
                        label: signInLabel(signInAgentType),
                        onClick: () => {
                          openSettingsWindow("agents", {
                            agentType: signInAgentType,
                          }).catch((err) => {
                            console.error(
                              "[AcpConnections] open agent settings:",
                              err
                            )
                          })
                        },
                      },
                    ]
                  : undefined,
            })
            break
          }
          const errorAgentType = nc?.agentType
          // Cursor refused a folder it does not trust: the fix is trusting it,
          // which only the user decides — the notification offers it, and says
          // what trusting allows.
          const untrustedFolder =
            e.code === "cursor_workspace_trust_required"
              ? cursorUntrustedFolder(e.message)
              : null
          // One per connection and code: the same refusal twice in a row, or
          // a second surface on the connection, refreshes it instead.
          const notificationKey = `acp-error:${connKey}:${e.code || e.message}`
          const refusedAttempt = untrustedFolder
            ? connectAttemptsRef.current.get(contextKey)
            : undefined
          notify({
            level: route.level,
            key: notificationKey,
            title: text,
            description: untrustedFolder
              ? t("backendErrors.cursorWorkspaceTrustRequiredDetail", {
                  agent: agentLabel,
                })
              : reason,
            evidence,
            actions: untrustedFolder
              ? [
                  {
                    label: t("actions.trustFolder"),
                    onClick: () => {
                      void trustCursorFolder({
                        contextKey,
                        connectionId: nc?.connectionId,
                        attempt: refusedAttempt,
                        refused: nc
                          ? {
                              agentType: nc.agentType,
                              workingDir: nc.workingDir,
                            }
                          : undefined,
                        refusalKey: notificationKey,
                        path: untrustedFolder,
                        agentLabel,
                      })
                    },
                  },
                ]
              : route.opensAgentSettings && errorAgentType
                ? [
                    {
                      label: t("actions.openAgentsSettings"),
                      onClick: () => {
                        openSettingsWindow("agents", {
                          agentType: errorAgentType,
                        }).catch((err) => {
                          console.error(
                            "[AcpConnections] open agent settings:",
                            err
                          )
                        })
                      },
                    },
                  ]
                : undefined,
          })
          break
        }
        case "session_load_failed": {
          flushAgentDeltas(contextKey)
          const nc = storeRef.current.connections.get(contextKey)
          if (!nc) break
          dispatch({
            type: "ACP_LOAD_ERROR",
            contextKey,
            ...presentLoadFailure(
              e.code,
              e.message,
              e.session_id,
              nc.agentType
            ),
          })
          break
        }
        case "available_commands":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "AVAILABLE_COMMANDS",
            contextKey,
            commands: e.commands,
          })
          break
        case "usage_update":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "USAGE_UPDATE",
            contextKey,
            usage: {
              used: e.used,
              size: e.size,
            },
          })
          break
        case "prompt_suggestion":
          flushAgentDeltas(contextKey)
          dispatch({
            type: "PROMPT_SUGGESTION",
            contextKey,
            text: e.text?.trim() || null,
          })
          break
        case "remote_control":
          // After the reply it follows, which can still be in the stream queue.
          flushAgentDeltas(contextKey)
          dispatch({
            type: "REMOTE_CONTROL",
            contextKey,
            remoteControl: e.remote_control
              ? {
                  session_url: e.remote_control.session_url ?? null,
                  ...(e.remote_control.at_startup ? { at_startup: true } : {}),
                }
              : null,
          })
          break
        case "connection_replaced":
          void followRef.current?.(contextKey, e.connection_id)
          break
      }
    },
    [
      dispatch,
      flushAgentDeltas,
      notifyTurnComplete,
      notifyTurnFailure,
      rememberResolvedIdentity,
      reportConfigOptionVerdict,
      presentBackendError,
      presentLoadFailure,
      rememberDelegationChild,
      retireTurnFailures,
      sessionFailureNotifyActions,
      signInLabel,
      sessionNotification,
      t,
      tChat,
      tFailure,
      trustCursorFolder,
    ]
  )

  // Latest-ref for the event handler, so nothing downstream has to depend on
  // `handleMappedEvent`'s identity. It closes over the i18n `t` / `tChat`,
  // which are only stable while the locale is unchanged — a language switch
  // (or any future unstable dep added to the callback) would otherwise churn
  // both the global `acp://event` subscription below and every
  // `setupAttachSubscription` consumer that hangs off `applyMappedEnvelope`.
  // Tauri's `listen` / `unlisten` are both async IPC, so re-running that
  // effect briefly leaves two listeners registered and every envelope is
  // delivered twice. Duplicate delivery is already idempotent — the
  // `lastAppliedSeq` guard below runs before the synchronous `EVENT_APPLIED`
  // dispatch — but the subscription should simply never churn in the first
  // place. See the mount-once regression test.
  const handleMappedEventRef = useRef(handleMappedEvent)
  // Re-sync each render so the latest closure is used at fire time.
  useEffect(() => {
    handleMappedEventRef.current = handleMappedEvent
  })

  // Apply a single envelope to the store. Shared by the legacy global
  // listener and the attach-protocol per-subscription handlers so dedup +
  // dispatch ordering + JS subscriber fan-out stays identical between
  // the two paths.
  const applyMappedEnvelope = useCallback(
    (contextKey: string, envelope: EventEnvelope) => {
      const conn = storeRef.current.connections.get(contextKey)
      if (conn && envelope.seq <= conn.lastAppliedSeq) return
      lastActivityRef.current.set(contextKey, Date.now())
      handleMappedEventRef.current(contextKey, envelope)
      dispatch({ type: "EVENT_APPLIED", contextKey, seq: envelope.seq })
      for (const ref of eventSubscribersRef.current) {
        try {
          ref.current(envelope)
        } catch (err) {
          console.error("[acp-context] subscriber threw:", err)
        }
      }
    },
    [dispatch]
  )

  /**
   * Catch a desktop surface up, right after it hydrated and was routed, on
   * what arrived for its connection while the snapshot was in flight — in seq
   * order, the snapshot's own seq deduping whatever it already covered:
   *   - the unmapped buffer: events NO surface routed, applied as a first
   *     delivery (`applyMappedEnvelope` — one-shot effects, subscriber
   *     fan-out);
   *   - `echoes` (`beginHydrationEchoes`): events another surface already
   *     handled, applied to this one's state only, exactly as the listener
   *     applies them to a second route.
   */
  const applyHydrationBacklog = useCallback(
    (contextKey: string, connectionId: string, echoes: EventEnvelope[]) => {
      const backlog = [
        ...consumeBufferedEvents(connectionId).map((envelope) => ({
          envelope,
          echo: false,
        })),
        ...echoes.map((envelope) => ({ envelope, echo: true })),
      ].sort((a, b) => a.envelope.seq - b.envelope.seq)
      for (const { envelope, echo } of backlog) {
        if (!echo) {
          applyMappedEnvelope(contextKey, envelope)
          continue
        }
        const conn = storeRef.current.connections.get(contextKey)
        if (conn && envelope.seq <= conn.lastAppliedSeq) continue
        lastActivityRef.current.set(contextKey, Date.now())
        handleMappedEventRef.current(contextKey, envelope, true)
        dispatch({ type: "EVENT_APPLIED", contextKey, seq: envelope.seq })
      }
    },
    [applyMappedEnvelope, consumeBufferedEvents, dispatch]
  )

  // Re-seed `DelegationProvider` bindings from a snapshot's active_delegations.
  // `delegation_started` / `delegation_completed` are transient — they mutate
  // no SessionState field, so they are NOT in `to_snapshot()` and (on the
  // snapshot attach path) are never replayed. Without this, a web/server client
  // that cold-attaches, re-attaches after a broadcast lag, or refreshes
  // mid-delegation never establishes the live binding: the card shows a
  // premature "completed" and no "查看会话" until the child finally finishes.
  // We synthesize the same envelopes the broker emits live and fan them ONLY to
  // the JS event subscribers (DelegationProvider), bypassing applyMappedEnvelope
  // so we neither run the store reducer (which has no case for these) nor touch
  // `lastAppliedSeq` / trip the seq-dedup. Idempotent with any live/replayed
  // event for the same `parent_tool_use_id` (DelegationProvider overwrites the
  // binding and `attachDelegationChild` early-returns when already attached).
  //
  // Each seed is flagged `seededFromSnapshot`: the child it names is already
  // mid-turn, so a DelegationProvider attaching it for the first time hydrates
  // it from its own snapshot. On the desktop firehose nothing else would carry
  // what it did before this client attached — including a permission it is
  // parked on, which would then be unanswerable from here.
  const seedDelegationsFromSnapshot = useCallback(
    (
      connectionId: string,
      activeDelegations: ActiveDelegationState[],
      eventSeq: number
    ) => {
      // Each child's conversation, before the subscribers attach it.
      for (const delegation of activeDelegations) {
        if (delegation.child_conversation_id > 0) {
          childConversationsRef.current.set(
            delegation.child_connection_id,
            delegation.child_conversation_id
          )
        }
      }
      const envelopes = buildDelegationSeedEnvelopes(
        connectionId,
        activeDelegations,
        eventSeq
      )
      for (const envelope of envelopes) {
        for (const ref of eventSubscribersRef.current) {
          try {
            ref.current(envelope, { seededFromSnapshot: true })
          } catch (err) {
            console.error(
              "[acp-context] delegation seed subscriber threw:",
              err
            )
          }
        }
      }
    },
    []
  )

  // Present a snapshot's `last_error` the way the live `error` event would
  // have been presented, before the patch hydrates the store.
  //
  // The wire carries the backend's raw English message plus its stable code;
  // hydrating that as-is made a refreshed browser (or a second client, or a
  // cold attach mid-session) show a different, untranslated sentence than the
  // client that watched the error happen. And only a `session`-kind error is
  // session state at all: an action verdict or a transcript card, replayed as
  // the session's standing error, would invent a problem.
  //
  // Held in a ref: the attach/hydrate callbacks below are deliberately
  // identity-stable (an empty dep array keeps a re-render from tearing down
  // and re-establishing live subscriptions), so they must not close over a
  // `t`-dependent callback directly.
  const presentSnapshotPatch = useCallback(
    (contextKey: string, patch: SnapshotPatch): SnapshotPatch => {
      if (patch.lastError === null) return patch
      const route = routeAcpError(patch.lastErrorCode)
      const conn = storeRef.current.connections.get(contextKey)
      if (route.kind !== "session") {
        // Never session state when it happened. The backend keeps only its
        // LATEST error, so this says nothing about a session error from before
        // it — keep whatever this client still holds (a fresh client simply
        // holds nothing).
        return {
          ...patch,
          lastError: conn?.error ?? null,
          lastErrorLevel: conn?.errorLevel ?? "error",
        }
      }
      const { text } = presentBackendError(
        patch.lastErrorCode,
        patch.lastError,
        null,
        conn ? getAgentLabel(conn.agentType) : "",
        conn?.agentType ?? null
      )
      return { ...patch, lastError: text, lastErrorLevel: route.level }
    },
    [presentBackendError]
  )
  const presentSnapshotPatchRef = useRef(presentSnapshotPatch)
  useEffect(() => {
    presentSnapshotPatchRef.current = presentSnapshotPatch
  }, [presentSnapshotPatch])

  // Tear down an attach subscription: detach the WS subscription so the
  // server-side forwarder task exits, and clear the local handle.
  // Idempotent — safe to call from disconnect, idle sweep, REKEY, and
  // REMOVE_ALL paths without checking whether a sub exists. No-op for
  // legacy (Tauri) connections that never went through
  // `setupAttachSubscription`.
  const teardownAttachSubscription = useCallback((contextKey: string) => {
    const sub = attachSubscriptionsRef.current.get(contextKey)
    if (!sub) return
    attachSubscriptionsRef.current.delete(contextKey)
    try {
      sub.detach()
    } catch (err) {
      console.warn("[acp-context] attach detach threw:", err)
    }
  }, [])

  /**
   * Settle a ConnectionState whose backend connection is gone but whose
   * terminal event never arrived.
   *
   * Without this the entry is IMMORTAL: `prompting` / `connecting` are skipped
   * by the idle sweep and (previously) by the keepalive touch, `connect()` and
   * `handleFocus` only act on `disconnected`/`error`, and `cancel()` swallows
   * the backend's "connection not found" — so the tab shows "responding" with a
   * dead Stop button until the app restarts. Flipping to `disconnected` (rather
   * than dropping the entry) keeps the agent/session identity around, so the
   * composer's Reconnect and the next `connect()` resume this session instead
   * of starting a new one.
   *
   * No-op unless the entry still points at THIS connection, so a settle racing
   * a re-spawn can't knock out the replacement.
   */
  const markConnectionGone = useCallback(
    (contextKey: string, connectionId: string): boolean => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn || conn.connectionId !== connectionId) return false
      if (conn.status === "disconnected" || conn.status === "error")
        return false
      releaseConnectionRoute(connectionId, contextKey)
      teardownAttachSubscription(contextKey)
      pendingUnmappedEventsRef.current.delete(connectionId)
      // Land what the intake is still coalescing while the connection still
      // has its entry: once it reads `disconnected` no conversation follows
      // it, and `streamFlushDelayMs` can be holding up to STREAM_FLUSH_MAX_MS
      // of a live reply when the liveness probe settles it.
      flushAgentDeltas(contextKey)
      dispatch({ type: "STATUS_CHANGED", contextKey, status: "disconnected" })
      return true
    },
    [
      dispatch,
      flushAgentDeltas,
      releaseConnectionRoute,
      teardownAttachSubscription,
    ]
  )

  // Params a reconnect would use: the LIVE connection wins (it carries what the
  // backend actually resolved — notably a sessionId minted after connect), with
  // the remembered request filling in what the store doesn't hold
  // (conversationId, and everything at all once the entry is gone).
  const resolveReconnectRequest = useCallback(
    (contextKey: string): ConnectRequest | null => {
      const conn = storeRef.current.connections.get(contextKey)
      // Broker-owned: its lifetime is the parent's delegation_started /
      // _completed pair, and disconnecting would kill a child the user never
      // spawned. Bail before falling back to any remembered params.
      if (conn?.isDelegationChild) return null
      const remembered = lastConnectParamsRef.current.get(contextKey)
      const agentType = conn?.agentType ?? remembered?.agentType
      if (!agentType) return null
      const agentInstance = conn
        ? sourceToReopen(conn)
        : remembered?.agentInstance
      return {
        agentType,
        ...(agentInstance ? { agentInstance } : {}),
        workingDir: conn?.workingDir ?? remembered?.workingDir ?? undefined,
        sessionId: conn?.sessionId ?? remembered?.sessionId ?? undefined,
        conversationId: remembered?.conversationId,
      }
    },
    []
  )

  /**
   * Open the conversation on screen again; any other one is opened when it is
   * shown. True when it does so now.
   */
  const reopenShown = useCallback(
    (contextKey: string): boolean => {
      if (storeRef.current.activeKey !== contextKey) return false
      // A connect under way finds out by itself.
      if (connectingKeysRef.current.has(contextKey)) return true
      const request = resolveReconnectRequest(contextKey)
      if (!request) return false
      connectRef
        .current?.(
          contextKey,
          request.agentType,
          request.workingDir,
          request.sessionId,
          request.conversationId,
          ...sourceArgument(request.agentInstance)
        )
        .catch(() => {
          // It publishes its own failure.
        })
      return true
    },
    [resolveReconnectRequest]
  )

  /**
   * The backend let go of a connection without a word of why: it heard nothing
   * of this page for too long (a locked phone, a network that was gone), or it
   * was restarted. Settles the entry, and opens the conversation on screen
   * again; any other one is opened when it is shown. True when it does so now,
   * or the conversation is known to go on at another one (`follow`).
   *
   * Not when the entry says that it ended: the agent quit, or somebody ended
   * it. And not when the connection before this one was lost right after it was
   * opened as well: something ends them, and would go on doing so.
   */
  const connectionLost = useCallback(
    (contextKey: string, connectionId: string): boolean => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn || conn.isDelegationChild) return false
      if (followingRef.current.get(contextKey)?.left === connectionId) {
        return true
      }
      if (!markConnectionGone(contextKey, connectionId)) return false
      const opened = openedRef.current.get(contextKey)
      const brief =
        opened && Date.now() - opened.at < BRIEF_CONNECTION_MS
          ? opened.brief + 1
          : 0
      openedRef.current.set(contextKey, { at: 0, brief })
      return brief <= 1 && reopenShown(contextKey)
    },
    [markConnectionGone, reopenShown]
  )

  // Open a Subscribe-with-Snapshot stream for `connectionId` and route its
  // frames into the store under `contextKey`. Returns the subscription
  // handle for cleanup, or `null` when the active transport doesn't
  // implement the attach protocol (caller falls back to the legacy
  // snapshot-fetch + global-listener flow).
  //
  // The subscription survives WS reconnects automatically — see
  // `WebEventStream.reattachAll`. Detach reasons are handled here:
  //   - lagged / server_shutdown: re-attach with current cursor so the
  //     consumer doesn't have to think about transient disconnects
  //   - connection_gone: open the conversation on screen again, clean up the
  //     store entry of any other (`connectionLost`)
  const setupAttachSubscription = useCallback(
    (
      contextKey: string,
      connectionId: string,
      sinceSeq: number | undefined
    ): EventStreamSubscription | null => {
      const stream = getEventStream()
      if (!stream) return null

      let activeSub: EventStreamSubscription | null = null
      // Where the transcript stood when this attach was answered. Taken by
      // the answer it came with: one that names none says nothing.
      let answeredSeq: number | undefined
      const takeAnsweredSeq = () => {
        const seq = answeredSeq
        answeredSeq = undefined
        return seq
      }
      const handlers: AttachHandlers = {
        onTranscriptSeq: (seq) => {
          answeredSeq = seq
          agentIntake.requireSeq(connectionId, seq)
        },
        onSnapshot: (snapshot) => {
          unseenConnectsRef.current.delete(contextKey)
          const seq = takeAnsweredSeq()
          // The session snapshot carries connection state only; the
          // transcript reloads through the intake (`agent://event`). Land
          // what the intake is coalescing first, so the state the snapshot
          // sets is never older than the transcript on screen.
          flushAgentDeltas(contextKey)
          const patch = presentSnapshotPatchRef.current(
            contextKey,
            denormalizeSnapshot(snapshot)
          )
          dispatch({ type: "HYDRATE_FROM_SNAPSHOT", contextKey, patch })
          reloadAfterReattach(patch.connectionId, seq)
          lastActivityRef.current.set(contextKey, Date.now())
          // Recover delegation bindings the snapshot carries but the transient
          // events don't (the load-bearing fix for the web-only "running shows
          // completed / no 查看会话" bug). Uses the snapshot's own connection_id
          // as the parent id.
          seedDelegationsFromSnapshot(
            patch.connectionId,
            patch.activeDelegations,
            patch.eventSeq
          )
        },
        onReplay: (events) => {
          // A gap caught up after the transport dropped: the transcript may
          // have lost envelopes too.
          reloadAfterReattach(connectionId, takeAnsweredSeq())
          // Catching up on a gap (reconnect / lagged detach) re-delivers events
          // that already happened. They belong in the UI, but replaying them
          // must not fire a burst of cues for turns that finished minutes ago.
          // Doubly true of OS notifications, which unlike a tone stay in the
          // notification centre until the user clears them by hand — and of
          // toasts, which would re-announce every notice of the gap at once,
          // and of a taskbar flash for a prompt that was answered long ago.
          envelopeEffectsMutedRef.current += 1
          try {
            withEventSoundsSuppressed(() =>
              withDesktopNotificationsSuppressed(() =>
                withWindowAttentionSuppressed(() => {
                  for (const envelope of events) {
                    applyMappedEnvelope(contextKey, envelope)
                  }
                })
              )
            )
          } finally {
            envelopeEffectsMutedRef.current -= 1
          }
        },
        onEvent: (envelope) => {
          applyMappedEnvelope(contextKey, envelope)
        },
        onDetached: (reason) => {
          if (reason === "lagged" || reason === "server_shutdown") {
            // Transient: re-attach with the latest cursor so we either
            // replay the gap (small) or hydrate fresh (large). For
            // server_shutdown the WS is closed, so the new attach frame
            // queues until reconnect; for lagged the WS is still open.
            const conn = storeRef.current.connections.get(contextKey)
            const newSinceSeq = conn?.lastAppliedSeq
            const newSub = stream.attach(
              connectionId,
              { sinceSeq: newSinceSeq },
              handlers
            )
            activeSub = newSub
            attachSubscriptionsRef.current.set(contextKey, newSub)
            return
          }
          // connection_gone: the backend has no such connection any more.
          const conn = storeRef.current.connections.get(contextKey)
          // The surface is on another one by now.
          if (conn && conn.connectionId !== connectionId) return
          attachSubscriptionsRef.current.delete(contextKey)
          // The composer that survives this is exactly the one whose Reconnect
          // button has to resume the session rather than start a new one.
          captureIdentityBeforeRemoval(contextKey)
          // It ended with an error, which the entry goes on telling for as long
          // as a surface shows it.
          if (
            conn?.error &&
            (conn.status === "disconnected" || conn.status === "error") &&
            heldOpenKeys().has(contextKey)
          ) {
            return
          }
          if (connectionLost(contextKey, connectionId)) return
          dispatch({ type: "CONNECTION_REMOVED", contextKey })
        },
      }

      activeSub = stream.attach(connectionId, { sinceSeq }, handlers)
      attachSubscriptionsRef.current.set(contextKey, activeSub)
      return activeSub
    },
    [
      agentIntake,
      applyMappedEnvelope,
      captureIdentityBeforeRemoval,
      connectionLost,
      dispatch,
      flushAgentDeltas,
      heldOpenKeys,
      reloadAfterReattach,
      seedDelegationsFromSnapshot,
    ]
  )

  // Single global event listener
  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | null = null

    // Web / remote-desktop transports: the backend no longer fans ACP
    // events through the WS firehose (Phase 5 dropped the `acp://event`
    // channel; per-connection attach streams are the sole delivery path).
    // Skip the legacy listener entirely — keeping it would register a
    // dead WebSocket subscription and waste a slot on every reconnect.
    // `waitForListenerReady` becomes an immediate no-op since the path
    // it was guarding (Tauri's app.emit handshake) doesn't exist here.
    if (getEventStream() !== null) {
      listenerReadyRef.current = true
      resolveListenerReadyWaiters()
      return
    }

    listenerReadyRef.current = false

    subscribe<EventEnvelope>("acp://event", (envelope) => {
      // Tauri webview path: the desktop frontend receives ACP events here
      // via `app.emit("acp://event", ...)`. Web / remote-desktop transports
      // skipped this useEffect above and route ACP events solely via the
      // per-connection attach streams.
      const routes = reverseMapRef.current.get(envelope.connection_id)
      if (!routes || routes.size === 0) {
        bufferUnmappedEvent(envelope)
        return
      }
      // Routed elsewhere while a surface of this connection is still
      // hydrating: keep it for that one too (`hydrationEchoesRef`).
      const hydrating = hydrationEchoesRef.current.get(envelope.connection_id)
      if (hydrating) {
        for (const echoes of hydrating) echoes.push(envelope)
      }

      // Deliver to EVERY surface routing this connection (see
      // `reverseMapRef`). Iterated over a copy: a handler may bind or release
      // a route re-entrantly, and mutating the live Set mid-iteration would
      // skip or double-deliver. Each surface keeps its own `lastAppliedSeq`,
      // so they dedup independently.
      let deliveredToAny = false
      for (const contextKey of Array.from(routes)) {
        // Seq dedup: skip envelopes already accounted for by a snapshot or a
        // prior delivery. snapshot.event_seq sets the lower bound; subsequent
        // envelopes with seq <= lastAppliedSeq are no-op duplicates.
        const conn = storeRef.current.connections.get(contextKey)
        if (conn && envelope.seq <= conn.lastAppliedSeq) {
          continue
        }
        // Touch activity on every incoming event
        lastActivityRef.current.set(contextKey, Date.now())
        // `deliveredToAny` doubles as "some surface already ran this
        // envelope's user-facing effects", so the sound / OS notification /
        // alert fire once no matter how many surfaces are watching.
        handleMappedEventRef.current(contextKey, envelope, deliveredToAny)
        deliveredToAny = true

        // Advance lastAppliedSeq after the event's effects have dispatched.
        // EVENT_APPLIED is idempotent (only advances if higher).
        dispatch({
          type: "EVENT_APPLIED",
          contextKey,
          seq: envelope.seq,
        })
      }

      // Fan out to JS-level subscribers (e.g. ConversationDetailPanel's
      // background turn_complete handler). Runs AFTER the reducer dispatches
      // and AFTER seq dedup, so subscribers see a consistent, deduped stream.
      // Unmapped events return early above and never reach here. Fired ONCE
      // per envelope no matter how many surfaces routed it — these subscribers
      // are keyed by connection, not by contextKey, and double-delivery would
      // e.g. re-register a delegation binding. One bad subscriber must not kill
      // the others — wrap each call in try/catch.
      if (!deliveredToAny) return
      for (const ref of eventSubscribersRef.current) {
        try {
          ref.current(envelope)
        } catch (err) {
          console.error("[acp-context] subscriber threw:", err)
        }
      }
    })
      .then((fn) => {
        if (cancelled) {
          fn()
        } else {
          unlisten = fn
          listenerReadyRef.current = true
          resolveListenerReadyWaiters()
        }
      })
      .catch(() => {
        listenerReadyRef.current = true
        resolveListenerReadyWaiters()
      })

    return () => {
      cancelled = true
      listenerReadyRef.current = false
      resolveListenerReadyWaiters()
      unlisten?.()
    }
    // Every dep here is stable for the component's life — each is either a
    // `useCallback(..., [])` or, in `dispatch`'s case, a `useCallback` whose
    // own deps are all `useCallback(..., [])` — so the subscription is
    // registered once per mount and torn down only on unmount. The event
    // handler deliberately isn't a dep; it's reached through
    // `handleMappedEventRef` so a changing closure can't churn the listener.
  }, [bufferUnmappedEvent, dispatch, resolveListenerReadyWaiters])

  // The transcript feed: every `agent://event` envelope goes through the one
  // intake, which routes it to the conversations viewing its connection.
  // Disposing on unmount drops every armed delta window — a timer surviving
  // the provider would apply into a store nothing is reading, and under a
  // test runner it outlives the test that armed it.
  useEffect(() => {
    const unsubscribe = subscribeAgentEvents((envelope) =>
      agentIntake.ingest(envelope)
    )
    return () => {
      unsubscribe()
      agentIntake.dispose()
    }
  }, [agentIntake])

  // The runtime store asks here which connection feeds a conversation, and
  // has the intake reload its snapshot (a stale page cursor, a gap).
  useEffect(() => {
    setLiveTranscriptDriver({
      connectionOf: connectionOfConversation,
      reload: (connectionId) => agentIntake.reload(connectionId),
    })
    return () => setLiveTranscriptDriver(null)
  }, [agentIntake, connectionOfConversation])

  /**
   * Ask the backend whether it still holds a live connection under this id.
   * `acp_touch_connection` answers `false` for BOTH "unknown id" and "already
   * terminal", which is exactly the question. A transport failure is
   * inconclusive, so it counts as alive — a flaky IPC must never settle a
   * healthy streaming session.
   */
  const isConnectionLiveOnBackend = useCallback(
    async (connectionId: string): Promise<boolean> => {
      try {
        return await acpTouchConnection(connectionId)
      } catch {
        return true
      }
    },
    []
  )

  // ── Backend keepalive + liveness reconciliation timer ──
  // Frontend is the only side that knows which conversation tabs the
  // user has open. Without this, the backend's idle sweep
  // (CODEG_ACP_IDLE_TIMEOUT_SECS, default 180s) would reap connections
  // backing visible tabs whenever the user was just reading without
  // sending — forcing them to re-spawn the agent on next message.
  // Touching only bumps last_activity_at; it does not emit any event.
  //
  // The touch doubles as a liveness probe, and every non-terminal state is
  // probed — not just `connected`. A `prompting` entry whose terminal event
  // went missing is otherwise unreachable: no sweep re-checks it and
  // `connect()` treats it as already connected, so the tab sits on
  // "responding" with a dead Stop button. `false` means the backend has no
  // live connection under that id, which is exactly the condition to settle.
  useEffect(() => {
    const pending = new Map<string, Set<string>>()
    let disposed = false
    const timer = setInterval(() => {
      const currentActiveKey = storeRef.current.activeKey
      const currentOpenTabKeys = heldOpenKeys()
      const seen = new Set<string>()
      const toTouch: { contextKey: string; connectionId: string }[] = []
      const consider = (contextKey: string) => {
        if (seen.has(contextKey)) return
        seen.add(contextKey)
        const conn = storeRef.current.connections.get(contextKey)
        if (!conn) return
        if (conn.status === "disconnected" || conn.status === "error") return
        // Broker-owned children come and go on the parent's schedule and are
        // released by `detachDelegationChild`; settling one here would fight
        // that lifecycle.
        if (conn.isDelegationChild) return
        toTouch.push({ contextKey, connectionId: conn.connectionId })
      }
      if (currentActiveKey) consider(currentActiveKey)
      for (const contextKey of currentOpenTabKeys) consider(contextKey)
      for (const { contextKey, connectionId } of toTouch) {
        // A slow IPC must not leave another unresolved probe on every tick.
        const contexts = pending.get(connectionId) ?? new Set<string>()
        if (contexts.has(contextKey)) continue
        contexts.add(contextKey)
        pending.set(connectionId, contexts)
        void isConnectionLiveOnBackend(connectionId)
          .then((live) => {
            if (!disposed && !live) connectionLost(contextKey, connectionId)
          })
          .finally(() => {
            contexts.delete(contextKey)
            if (contexts.size === 0) pending.delete(connectionId)
          })
      }
    }, CONNECTION_KEEPALIVE_INTERVAL_MS)

    return () => {
      disposed = true
      clearInterval(timer)
    }
  }, [connectionLost, heldOpenKeys, isConnectionLiveOnBackend])

  /**
   * Let go of `contextKey`'s connection without ending it, when another view
   * in this window still shows it: that view takes over as the owner. Returns
   * false when nobody else does, and the caller tears the connection down.
   *
   * For a view that merely went away (closed, or swept as idle). Ending the
   * agent there would drop the session under the view still open. An explicit
   * disconnect, restart or agent switch does mean to end it. The transcript
   * needs no handing over: it is kept per connection, not per view.
   */
  const handOffConnection = useCallback(
    (contextKey: string, connectionId: string): boolean => {
      let heir: ConnectionState | null = null
      for (const [key, conn] of storeRef.current.connections) {
        if (
          key === contextKey ||
          conn.connectionId !== connectionId ||
          conn.isDelegationChild ||
          conn.status === "disconnected" ||
          conn.status === "error"
        ) {
          continue
        }
        heir = conn
        break
      }
      if (!heir) return false
      dispatch({ type: "VIEWER_PROMOTED", contextKey: heir.contextKey })
      captureIdentityBeforeRemoval(contextKey)
      teardownAttachSubscription(contextKey)
      releaseConnectionRoute(connectionId, contextKey)
      lastActivityRef.current.delete(contextKey)
      dispatch({ type: "CONNECTION_REMOVED", contextKey })
      return true
    },
    [
      captureIdentityBeforeRemoval,
      dispatch,
      releaseConnectionRoute,
      teardownAttachSubscription,
    ]
  )

  // ── Idle sweep timer ──
  // Complements the backend keepalive: this sweep targets connections
  // that are NOT in `openTabKeys ∪ {activeKey}` — i.e. connections the
  // frontend opened but is no longer surfacing to the user (panel
  // dismissed, navigated away). The backend's own idle sweep would
  // reap them on its 60s cadence regardless; doing it here too keeps
  // the React store free of stale entries and triggers an explicit
  // disconnect rather than waiting for the backend's own timeout.
  // Connections backing currently-open tabs are never reaped here —
  // those are kept alive by the keepalive loop above.
  useEffect(() => {
    const timer = setInterval(() => {
      const now = Date.now()
      const currentActiveKey = storeRef.current.activeKey

      const currentOpenTabKeys = heldOpenKeys()
      const toDisconnect: { contextKey: string; connectionId: string }[] = []
      for (const [contextKey, conn] of storeRef.current.connections) {
        if (contextKey === currentActiveKey) continue
        if (currentOpenTabKeys.has(contextKey)) continue
        if (conn.status === "prompting" || conn.status === "connecting") {
          continue
        }
        if (conn.status !== "connected") continue
        // Delegation children are owned by the broker — the
        // delegation_completed event is the only signal that should
        // tear them down (via detachDelegationChild). The idle sweep
        // would otherwise call acpDisconnect on a backend connection
        // still mid-prompt for the parent's tool_use.
        if (conn.isDelegationChild) continue
        // Viewers don't own their backend connection — acpDisconnect here
        // would kill another client's agent. The viewer is torn down when its
        // tab unmounts (disconnect's isViewer branch detaches it).
        if (conn.isViewer) continue
        // Work a disconnect would destroy — launched-but-unresolved background
        // work on either the watcher's count or the AIR task table, or Remote
        // Control (see `isConnectionBusy`). The same gate the unmount and
        // preview releases use, so the busy owner a closed tab left behind
        // becomes reclaimable here once its work settles: the watcher's
        // `outstanding: 0` or the task's terminal frame re-arms this sweep.
        if (isConnectionBusy(conn)) continue
        const lastActive = lastActivityRef.current.get(contextKey) ?? 0
        if (now - lastActive > CONNECTION_IDLE_TIMEOUT_MS) {
          toDisconnect.push({
            contextKey,
            connectionId: conn.connectionId,
          })
        }
      }

      for (const { contextKey, connectionId } of toDisconnect) {
        if (handOffConnection(contextKey, connectionId)) continue
        void acpDisconnect(connectionId, true)
          .catch((error: unknown) => isConnectionGoneError(error))
          .then((released) => {
            if (
              released === false ||
              storeRef.current.connections.get(contextKey)?.connectionId !==
                connectionId
            )
              return
            releaseConnectionRoute(connectionId, contextKey)
            teardownAttachSubscription(contextKey)
            lastActivityRef.current.delete(contextKey)
            pendingUnmappedEventsRef.current.delete(connectionId)
            // Reclaimed for idleness, not closed: the tab is still open and its
            // Reconnect button must resume this session, not start a new one.
            captureIdentityBeforeRemoval(contextKey)
            dispatch({ type: "CONNECTION_REMOVED", contextKey })
          })
          .catch(() => {})
      }
    }, IDLE_SWEEP_INTERVAL_MS)

    return () => clearInterval(timer)
  }, [
    captureIdentityBeforeRemoval,
    dispatch,
    handOffConnection,
    heldOpenKeys,
    releaseConnectionRoute,
    teardownAttachSubscription,
  ])

  // Disconnect every idle owned connection on unmount
  useEffect(() => {
    const reverseMap = reverseMapRef.current
    const attachSubs = attachSubscriptionsRef.current
    const hydrationOwners = hydrationEchoOwnersRef.current
    const pendingConnectRequests = pendingConnectRequestsRef.current
    const connecting = connectingKeysRef.current
    const following = followingRef.current
    // Capture the store ref at effect-setup time so the cleanup
    // function doesn't read a moving target (`storeRef.current` is the
    // same object across renders by design, but the lint rule
    // `react-hooks/exhaustive-deps` flags reading it inside cleanup
    // because in the general case a ref's `.current` can be replaced).
    const store = storeRef.current
    return () => {
      // Cancelled waits settle immediately; their finally blocks must not
      // replay a queued connect into a Provider that has just unmounted.
      pendingConnectRequests.clear()
      for (const { stop } of connecting.values()) stop.abort()
      for (const { stop } of following.values()) stop.abort()
      for (const owner of Array.from(hydrationOwners.values())) {
        owner.cancel()
      }
      // A connection can be routed by several surfaces (see `reverseMapRef`);
      // tear it down at most once, only if at least one of them OWNS it, and
      // not while any owner still has work in flight.
      for (const [connectionId, contextKeys] of reverseMap) {
        let owned = false
        let busy = false
        for (const contextKey of contextKeys) {
          // Delegation-child entries are not real user-facing
          // connections — the broker owns their backend lifecycle and
          // will tear them down when the parent's delegation resolves.
          // Calling acpDisconnect on them here would race the broker's
          // own one-shot teardown and emit a benign-but-noisy "unknown
          // connection" error from the backend.
          const conn = store.connections.get(contextKey)
          if (conn?.isDelegationChild) continue
          // Viewers attach to a connection another client owns — never
          // acpDisconnect it on our unmount. The attach-sub detach loop below
          // releases our read-only subscription cleanly.
          if (conn?.isViewer) continue
          owned = true
          // Nobody asked to stop anything: the tree is going away under a live
          // page (the i18n boot gate swaps it out while a new locale loads).
          // A busy owner is left to the backend sweep, which spares it until
          // its work settles — the same rule as a closed tab.
          if (conn && isConnectionBusy(conn)) busy = true
        }
        if (owned && !busy) acpDisconnect(connectionId, true).catch(() => {})
      }
      for (const [, sub] of attachSubs) {
        try {
          sub.detach()
        } catch {
          // best-effort during teardown
        }
      }
    }
  }, [])

  // The contextKey of the local entry that OWNS the given backend connection —
  // i.e. the one whose teardown `acpDisconnect`s the agent — or null when this
  // client doesn't own it.
  //
  // Non-owning entries (viewers, delegation children — the work-task transcript
  // dialog attaches the task's OWN connection that way) are deliberately NOT
  // ownership. Counting them inverted the guard: with the transcript viewer
  // open, a tab opening the same conversation was refused the viewer path,
  // fell through to `acpConnect`, got the SAME backend connection back by
  // reuse, and registered itself as its owner — so closing that tab killed the
  // running task's agent.
  //
  // NOT the predicate for "may I tear this connection down?" — see
  // `isConnectionReferencedLocally`.
  const localOwnerKeyOf = useCallback((connectionId: string) => {
    for (const [key, conn] of storeRef.current.connections) {
      if (conn.connectionId !== connectionId) continue
      if (conn.isViewer || conn.isDelegationChild) continue
      return key
    }
    return null
  }, [])

  // True when ANY local surface references the connection — owner, viewer,
  // delegation child, or a bare firehose route. This is the teardown guard: an
  // abandoned/superseded `connect()` must only `acpDisconnect` a connection it
  // actually created, and the backend dedups by (agent, cwd, session), so
  // `acpConnect` can hand back one that is already on screen somewhere. A
  // transcript viewer counts here even though it does not count as OWNERSHIP:
  // it does not license a teardown, but it does prove someone is watching, and
  // disconnecting would kill the agent out from under them.
  const isConnectionReferencedLocally = useCallback((connectionId: string) => {
    if (reverseMapRef.current.has(connectionId)) return true
    for (const conn of storeRef.current.connections.values()) {
      if (conn.connectionId === connectionId) return true
    }
    return false
  }, [])

  const noteOpened = useCallback((contextKey: string) => {
    openedRef.current.set(contextKey, {
      at: Date.now(),
      brief: openedRef.current.get(contextKey)?.brief ?? 0,
    })
  }, [])

  // Attach this client to a live backend connection. One that a message of
  // this surface's is starting is its own; one ANOTHER client owns is
  // attached to as a viewer (cross-client live streaming): a NON-OWNING,
  // co-controlling client that streams the same turn and may also drive the
  // shared agent (sendPrompt/cancel go to the owner's connection, serialized
  // server-side by its prompt_lock; turn-level concurrency rejection is tracked
  // as a follow-up). The one hard invariant: a viewer's teardown DETACHES,
  // never `acpDisconnect`s — that would kill the owner's agent. Generalizes
  // `attachDelegationChild`: Subscribe-with-Snapshot attach on web, snapshot-
  // hydrate + firehose reverse-map on desktop.
  //
  // ALWAYS a COLD attach (no `sinceSeq`): the client has applied no prior
  // events, so it must receive a full snapshot of the in-flight turn — passing
  // the discovered `event_seq` as a cursor could yield only a post-cursor
  // replay and miss all earlier live state. Reconnects re-attach with the
  // running `lastAppliedSeq` (see `setupAttachSubscription.onDetached`).
  //
  // Returns `false` when the connection turned out to be already gone, so the
  // caller can fall through and spawn/own one instead of leaving a surface
  // attached to nothing.
  const attachToLive = useCallback(
    async (
      contextKey: string,
      connectionId: string,
      agentType: AgentType,
      workingDir: string | null,
      isViewer = !startedBySendRef.current.has(contextKey)
    ): Promise<boolean> => {
      dispatch({
        type: "CONNECTION_CREATED",
        contextKey,
        connectionId,
        agentType,
        workingDir,
        isViewer,
      })
      noteOpened(contextKey)
      lastActivityRef.current.set(contextKey, Date.now())

      const stream = getEventStream()
      if (stream) {
        // Web / remote: the per-connection WS attach delivers snapshot +
        // replay + live events atomically over the same socket.
        setupAttachSubscription(contextKey, connectionId, undefined)
        return true
      }

      // Desktop firehose: the global `acp://event` stream only carries FUTURE
      // events, so fetch a snapshot to backfill the in-flight turn, then route
      // this connection's events via the reverse-map and drain anything that
      // arrived while the snapshot was in flight — including what another
      // surface already routing it received meanwhile. Mirrors the legacy
      // owner path in `connect()`.
      const backlog = beginHydrationEchoes(contextKey, connectionId)
      let patch: import("@/lib/snapshot-denormalize").SnapshotPatch | null =
        null
      // `null` (as opposed to a thrown error) is the backend saying it holds no
      // state under this id — i.e. the connection is definitively gone, not
      // merely unreachable.
      let connectionGone = false
      try {
        const snapshot = await Promise.race([
          acpGetSessionSnapshot(connectionId),
          backlog.cancelledSnapshot,
        ])
        if (snapshot && !backlog.cancelled)
          patch = denormalizeSnapshot(snapshot)
        else connectionGone = true
      } catch (e) {
        console.warn(
          "[acp-context] attach snapshot fetch failed for",
          connectionId,
          e
        )
      }
      backlog.stop()
      if (backlog.cancelled) return true
      // Detach race: the tab may have disconnected (disconnect() removed the
      // entry) while the snapshot fetch was in flight. Re-check the store still
      // holds THIS connection BEFORE applying the snapshot, seeding
      // delegations, or installing firehose routing — otherwise we'd hydrate /
      // seed child streams / route for a surface no one is watching anymore.
      if (
        storeRef.current.connections.get(contextKey)?.connectionId !==
        connectionId
      ) {
        return true
      }
      if (connectionGone) {
        // The owner tore the connection down between discovery and this
        // snapshot. That window is small but routinely hit: a work-task run
        // disconnects within milliseconds of `TurnComplete`. Attaching anyway
        // would strand the tab on `connecting` FOREVER — no event can arrive on
        // a dead id, the idle sweep skips viewers, and `connect()` refuses to
        // retry any entry that isn't `disconnected`/`error`. Drop the stillborn
        // entry and tell the caller to spawn/own instead.
        releaseConnectionRoute(connectionId, contextKey)
        pendingUnmappedEventsRef.current.delete(connectionId)
        lastActivityRef.current.delete(contextKey)
        dispatch({ type: "CONNECTION_REMOVED", contextKey })
        return false
      }
      if (patch) {
        dispatch({
          type: "HYDRATE_FROM_SNAPSHOT",
          contextKey,
          patch: presentSnapshotPatchRef.current(contextKey, patch),
        })
        seedDelegationsFromSnapshot(
          patch.connectionId,
          patch.activeDelegations,
          patch.eventSeq
        )
      }
      bindConnectionRoute(connectionId, contextKey)
      applyHydrationBacklog(contextKey, connectionId, backlog.echoes)
      return true
    },
    [
      applyHydrationBacklog,
      beginHydrationEchoes,
      bindConnectionRoute,
      dispatch,
      noteOpened,
      releaseConnectionRoute,
      seedDelegationsFromSnapshot,
      setupAttachSubscription,
    ]
  )

  // What a conversation runs on, by its id: the connection that is live for
  // it, if one is, and the agent it goes on with. `null` when that can't be
  // said. `sessionId` and `agentType`, what the caller believes, are for an
  // older backend, which finds a connection whose first prompt is still to
  // come by them.
  const lookUpConversation = useCallback(
    async (
      conversationId: number,
      sessionId: string | undefined,
      agentType: AgentType,
      signal: AbortSignal
    ): Promise<FollowedConversation | null> => {
      try {
        const found = await acpFollowConversation(
          conversationId,
          sessionId,
          agentType,
          {
            untilAnswered: true,
            timeoutMs: CONNECT_QUESTION_TIMEOUT_MS,
            signal,
          }
        )
        if (found?.agent_type) noteAgentFound(conversationId, found.agent_type)
        return found
      } catch (e) {
        if (!signal.aborted) {
          console.warn(
            "[acp-context] connection discovery failed for conversation",
            conversationId,
            e
          )
        }
        return null
      }
    },
    []
  )

  const connect = useCallback(
    async (
      contextKey: string,
      agentType: AgentType,
      workingDir?: string,
      sessionId?: string,
      conversationId?: number,
      agentInstance?: AgentInstanceId
    ) => {
      const request: ConnectRequest = {
        agentType,
        workingDir,
        sessionId,
        conversationId,
        ...(agentInstance ? { agentInstance } : {}),
      }
      const source = requestedSource(request)
      // Remember BEFORE the in-flight early return and before the preflight can
      // throw: a connect that never produced a store entry is precisely when
      // `reconnect()` has nothing else to go on.
      lastConnectParamsRef.current.set(contextKey, request)
      connectAttemptsRef.current.set(
        contextKey,
        (connectAttemptsRef.current.get(contextKey) ?? 0) + 1
      )
      const inFlight = connectingKeysRef.current.get(contextKey)
      if (inFlight) {
        // Parked: the call in flight runs this next, unless a newer request
        // replaces it first. The surface is waiting on THIS request from now
        // on, so it is what the pending marker names — a draft that switched
        // agents mid-connect shows the agent picked last, not the one it left.
        pendingConnectRequestsRef.current.set(contextKey, request)
        if (!sameConnectRequest(inFlight.request, request)) {
          inFlight.stop.abort()
        }
        setConnectPending(contextKey, {
          agentType,
          workingDir: workingDir ?? null,
        })
        setConnectError(contextKey, null)
        return
      }
      const stop = new AbortController()
      const { signal } = stop
      connectingKeysRef.current.set(contextKey, { request, stop })
      // Reactive twin of `connectingKeysRef` (a plain ref nothing can observe).
      // Published BEFORE the first await so the establishment leg — which for a
      // historical session is the whole multi-second resume — reads as
      // `connecting` in the UI instead of as a blank `null`. Set here, in step
      // with `connectingKeysRef`, so the two retire together: the `finally`
      // clears both, covering the abandoned/superseded returns inside the try
      // as well as a throwing preflight.
      setConnectPending(contextKey, {
        agentType,
        workingDir: workingDir ?? null,
      })
      // A new attempt retires the last one's failure: the heart gives way to
      // the `connecting` state and turns red again only if THIS attempt fails
      // too.
      setConnectError(contextKey, null)
      // Publish THIS attempt's failure.
      const publishConnectError = (info: ConnectErrorInfo) => {
        setConnectError(contextKey, info)
        // The banner over the conversation says it, and only the banner.
        if (!info.loadFailure) notifyConnectError(contextKey, info)
      }

      // What runs a conversation with a row is not the caller's to say but its
      // row's, which may have moved to another agent since it was read here:
      // the live connection has it, else the backend is asked.
      const row = rowOf(request)
      const entry = storeRef.current.connections.get(contextKey)
      const live =
        entry && entry.status !== "disconnected" && entry.status !== "error"
          ? entry
          : null
      let agent = row !== null && live ? live.agentType : agentType
      const runsOn = (now: AgentType) => {
        agent = now
        const remembered = lastConnectParamsRef.current.get(contextKey)
        if (remembered?.agentType === now) return
        // The session the caller names was the other agent's.
        rememberResolvedIdentity(contextKey, {
          agentType: now,
          sessionId: undefined,
        })
        setConnectPending(contextKey, {
          agentType: now,
          workingDir: workingDir ?? null,
        })
      }

      // An answer lost on the way is asked for again: only the server's own
      // word that it can't be done is a failure of this connect.
      const asking = {
        untilAnswered: true,
        timeoutMs: CONNECT_QUESTION_TIMEOUT_MS,
        signal,
      }
      // Only a conversation with a row can be live elsewhere: a brand-new one
      // has no owner yet, so we spawn + own.
      const lookUp = async (id: number) => {
        const found = await lookUpConversation(id, sessionId, agentType, signal)
        if (!signal.aborted && found?.agent_type) runsOn(found.agent_type)
        return found
      }
      const readStatus = async (of: AgentType) => acpGetAgentStatus(of, asking)
      // A surface without a live connection needs this answer as well as the
      // preflight's. Asked for together: over a slow link every answer waited
      // for on its own keeps the conversation closed that much longer.
      const discovery = row !== null && !live ? lookUp(row) : null
      const preflight = { of: agent, status: readStatus(agent) }
      // Nobody may be left to wait for it.
      preflight.status.catch(() => {})

      try {
        // Preflight: read the agent's status and stop here if it is off or
        // not offered on this platform. One that isn't installed is refused
        // by the backend, which never downloads or installs it for a
        // connection: that is up to the user, in Agent Settings.
        //
        // Every failure below is published with `publishConnectError` — a
        // notification with the settings / retry actions, and the error state
        // of the surface's connection-status heart. It is thrown as an
        // "alerted" error so the catch-all at the bottom doesn't publish a
        // second, vaguer copy of it.
        await discovery
        if (signal.aborted) return
        let configuredAgent: AcpAgentStatus
        try {
          configuredAgent = await (agent === preflight.of
            ? preflight.status
            : readStatus(agent))
        } catch (error) {
          if (signal.aborted) return
          const reason = t("unableReadAgentConfig", {
            message: toErrorMessage(error),
          })
          publishConnectError({
            agentType: agent,
            title: t("connectFailedTitle", { agent: getAgentLabel(agent) }),
            detail: reason,
            opensAgentSettings: true,
          })
          throw createAlertedError(reason)
        }
        if (signal.aborted) return

        const blocked = resolveConnectBlockState(configuredAgent)
        if (blocked.kind !== "none") {
          publishConnectError({
            agentType: agent,
            title: t("connectFailedTitle", { agent: getAgentLabel(agent) }),
            detail: blocked.reason,
            opensAgentSettings: true,
          })
          throw createAlertedError(blocked.reason)
        }

        // The surface was closed a moment ago and its connection is still being
        // ended (over a slow link that takes a while). Taken for an open one,
        // it would end under the surface that just opened.
        const ending = endingRef.current.get(contextKey)
        if (ending) {
          await ending
          if (signal.aborted) return
        }
        // Its conversation went on at another connection, which is about to
        // take this one's place.
        const following = followingRef.current.get(contextKey)
        if (following && following.left !== null) {
          await following.done
          if (signal.aborted) return
        }

        const nextWorkingDir = workingDir ?? null
        let existing = storeRef.current.connections.get(contextKey)
        // Stale-state gate. The fast path below trusts any non-terminal status
        // as "already connected", which is what makes a routing-less
        // `prompting` / `connecting` entry unrecoverable — the tab keeps saying
        // "responding" and re-opening it changes nothing, because this very
        // return fires. Those two states are also the only ones no sweep ever
        // re-checks, so verify them against the backend before trusting them.
        // `connected` is deliberately not probed: the keepalive already touches
        // it every cycle and settles it when it goes away.
        if (
          existing &&
          (existing.status === "prompting" || existing.status === "connecting")
        ) {
          const staleId = existing.connectionId
          const rekeysBefore = rekeyGenerationRef.current.get(contextKey) ?? 0
          if (!(await isConnectionLiveOnBackend(staleId))) {
            const now = followingRef.current.get(contextKey)
            if (now?.left === staleId) await now.done
            else markConnectionGone(contextKey, staleId)
          }
          // Re-read: the probe awaited, and `markConnectionGone` (or a live
          // event, or a concurrent disconnect) may have moved this entry.
          existing = storeRef.current.connections.get(contextKey)
          if (signal.aborted) return
          // The entry we were probing LEFT this key while we awaited
          // (`markConnectionGone` keeps it — it only flips the status — and the
          // sweeps skip the two states we probe, so something else moved it).
          // Two very different reasons:
          //   * another key's orphan rescue REKEYED it, and the entry is now
          //     over there. Continuing would reach this call's own orphan
          //     rescue and drag the connection straight back to a surface that
          //     just gave it up. Bail.
          //   * the connection is simply gone — the web attach handler drops
          //     the entry on `connection_gone`. Nothing to protect, and bailing
          //     would leave the tab with no connection and no retry (the
          //     auto-connect effect doesn't re-fire on status changes). Carry
          //     on and build one.
          // Which one happened is HISTORY, not state: `rekeyGenerationRef`
          // records it, because two surfaces can legally share a connection id
          // (backend dedup) and a rekey destination can itself be torn down
          // before we get here — so who currently references the id answers
          // neither question.
          if (
            !existing &&
            (rekeyGenerationRef.current.get(contextKey) ?? 0) !== rekeysBefore
          ) {
            return
          }
        }
        if (existing) {
          if (
            (row !== null || existing.agentType === agentType) &&
            connectionOnRequestedSource(existing, request) &&
            existing.workingDir === nextWorkingDir &&
            existing.status !== "disconnected" &&
            existing.status !== "error"
          ) {
            return
          }
          if (
            existing.status !== "disconnected" &&
            existing.status !== "error"
          ) {
            // A viewer doesn't own the backend connection — detach only, never
            // acpDisconnect (that would kill the owner's agent). Owners are
            // disconnected normally before re-spawning under new params.
            if (!existing.isViewer) {
              await acpDisconnect(existing.connectionId).catch(() => {})
            }
            releaseConnectionRoute(existing.connectionId, contextKey)
            teardownAttachSubscription(contextKey)
            lastActivityRef.current.delete(contextKey)
            pendingUnmappedEventsRef.current.delete(existing.connectionId)
            // Routing is gone, so this entry can no longer be settled by an
            // event. Retire it now rather than counting on the `acpConnect`
            // below to overwrite it: a spawn that throws (agent removed
            // mid-session), is abandoned, or is superseded returns early and
            // would otherwise leave a routing-less non-terminal entry — the
            // same immortal "responding" state this gate exists to prevent.
            captureIdentityBeforeRemoval(contextKey)
            dispatch({ type: "CONNECTION_REMOVED", contextKey })
          }
        }

        // Orphan rescue only moves an owner once its view has let go of it.
        // Concurrent views of the same session must go through discovery.
        // This handles tab close+reopen for newly-created conversations:
        // the original tab's contextKey (e.g. "new-XXXX") differs from the
        // one the conversation gets when it is opened from the sidebar, and
        // the orphaned connection holds the in-flight live state (retry
        // banner, session failures, etc.) that we want to preserve across the
        // remount.
        if (!existing && sessionId) {
          const held = heldOpenKeys()
          const { connections, activeKey, keyListeners } = storeRef.current
          let orphanKey: string | null = null
          let orphanConn: ConnectionState | null = null
          for (const [key, conn] of connections) {
            // A mounted useConnection still subscribes after another view
            // takes focus, even if the first view isn't a registered tab.
            if (
              key === contextKey ||
              key === activeKey ||
              held.has(key) ||
              keyListeners.has(key) ||
              conn.isViewer ||
              conn.isDelegationChild
            ) {
              continue
            }
            if (
              conn.sessionId === sessionId &&
              conn.agentType === agent &&
              connectionOnRequestedSource(conn, request) &&
              conn.workingDir === nextWorkingDir &&
              conn.status !== "disconnected" &&
              conn.status !== "error"
            ) {
              orphanKey = key
              orphanConn = conn
              break
            }
          }
          if (orphanKey && orphanConn) {
            // Land the orphan's coalesced deltas while it still HAS an entry:
            // with none, no conversation follows the connection, so anything
            // still in its window would wait for the next snapshot.
            flushAgentDeltas(orphanKey)
            // The entry MOVES (REKEY_CONNECTION below deletes `orphanKey`), so
            // its route has to move with it — a stale orphan-key route would
            // deliver this connection's events to a contextKey with no entry.
            bindConnectionRoute(orphanConn.connectionId, contextKey)
            releaseConnectionRoute(orphanConn.connectionId, orphanKey)
            // Record that `orphanKey` lost its entry to a rekey, for any
            // connect() of that key currently parked on an await.
            rekeyGenerationRef.current.set(
              orphanKey,
              (rekeyGenerationRef.current.get(orphanKey) ?? 0) + 1
            )
            const lastActivity = lastActivityRef.current.get(orphanKey)
            lastActivityRef.current.delete(orphanKey)
            lastActivityRef.current.set(contextKey, lastActivity ?? Date.now())
            // Migrate any active attach subscription from the orphan key to
            // the new key. The handlers' contextKey was captured by closure
            // at attach time, so a simple Map rename would leave events
            // dispatching to the (now-removed) orphan key. Detach + re-attach
            // with the current cursor is correct: the attach response is
            // either a (possibly empty) replay or a fresh snapshot, both
            // converge on the same state.
            const orphanCursor = orphanConn.lastAppliedSeq
            teardownAttachSubscription(orphanKey)
            dispatch({
              type: "REKEY_CONNECTION",
              fromKey: orphanKey,
              toKey: contextKey,
            })
            setupAttachSubscription(
              contextKey,
              orphanConn.connectionId,
              orphanCursor
            )
            return
          }
        }

        // Cross-client viewer attach. Before spawning a NEW backend agent, ask
        // whether another client already holds a LIVE connection for this
        // persisted conversation; if so, attach to it as a (co-controlling)
        // both clients stream the same in-flight turn (fixes desktop→browser
        // streaming).
        // Best-effort: a discovery failure falls through to the owner spawn.
        if (row !== null) {
          const discovered = await (discovery ?? lookUp(row))
          // Discovery awaited: a disconnect() or a newer connect() for this key
          // may have landed meanwhile. The finally block clears up, so a bare
          // return is safe.
          if (signal.aborted) return
          // Attach as a viewer unless WE are the owner. The question is
          // deliberately "owned by this contextKey", not "owned locally at
          // all": the guard exists to stop a surface demoting ITSELF to a
          // viewer of its own connection on a re-render (nobody would
          // `acpDisconnect` it, leaking the agent process). A DIFFERENT local
          // surface — a canvas detail card for a conversation already open in
          // a workspace tab — must take the viewer path for the same reason a
          // second browser client does: falling through to `acpConnect` would
          // spawn a second agent CLI on the same session.
          const liveId = discovered?.connection_id ?? null
          if (liveId !== null && localOwnerKeyOf(liveId) !== contextKey) {
            const attached = await attachToLive(
              contextKey,
              liveId,
              agent,
              nextWorkingDir
            )
            // Attached (or superseded) — done. Otherwise the connection died
            // between discovery and the attach, so fall through and spawn one
            // rather than leaving a viewer bound to a dead id.
            if (attached) return
          }
        }

        // Wait for the legacy global listener to register so Tauri's drain
        // path picks up any events emitted between acpConnect returning
        // and reverseMap.set below. Web/remote use attach which doesn't
        // need this gate, but the wait is a fast no-op once the initial
        // subscribe resolves.
        await waitForListenerReady()
        // Ship the new-conversation default (mode + per-config values,
        // persisted per agentType in localStorage) up to the backend at
        // connect time, with the conversation's id when it is an existing one:
        // the backend then replays that conversation's OWN stored selection
        // instead, and uses the default only for a draft or (once) a legacy
        // conversation that never recorded one (codeg#1179).
        //
        // Previously: ship the user's saved selector preferences up to the
        // backend at connect time. The backend applies them on the freshly-attached
        // session before emitting `session_modes` / `session_config_options`,
        // so by the time the frontend sees those events (or a snapshot frame
        // on the Subscribe-with-Snapshot attach), `current_mode_id` and
        // `current_value` already reflect the user's preferences. This
        // eliminates the prior "intercept event → overwrite locally → sync
        // back to agent" path, which fixed new-conversation flow but quietly
        // regressed when the snapshot path replaced the event path on tab
        // re-open (the snapshot frame doesn't carry a `session_modes` event,
        // so the apply-on-event hook never fired).
        // With any one-off selection this surface was opened with (the ask
        // composer's pick, `setConnectSelection`) laid over the default.
        const savedPrefs = getSavedPrefsForConnect(agent, contextKey)
        const unseen = unseenConnectsRef.current.get(contextKey)
        unseenConnectsRef.current.delete(contextKey)
        const requestId =
          unseen && sameConnectRequest(unseen.request, request)
            ? unseen.requestId
            : randomUUID()
        const opened = await acpConnect(
          agent,
          workingDir,
          agent === agentType ? sessionId : undefined,
          savedPrefs.modeId,
          savedPrefs.configValues,
          row,
          source,
          { requestId, signal, follow: row !== null }
        )
        const { connectionId, started } = opened

        // If this connect was stopped while it was in flight and there is a
        // connection all the same (a transport that can't end the call), tear
        // it down immediately instead of registering it — but tear down
        // ONLY what this connect actually created. The backend dedups by
        // (agent, cwd, session), so `acpConnect` may have handed back a
        // connection this client already holds under another contextKey (a
        // session still running in / behind another tab). Killing that one
        // would end a turn nobody asked to stop; it stays reachable at its own
        // key and is reclaimed by the sweeps. The same goes for one another
        // client holds.
        if (signal.aborted) {
          if (started && !isConnectionReferencedLocally(connectionId)) {
            acpDisconnect(connectionId).catch(() => {})
          }
          return
        }
        if (opened.agentType) runsOn(opened.agentType)
        // Open already, though discovery found none a moment ago: another
        // client opened it meanwhile, and closing this surface must not end it.
        if (!started && localOwnerKeyOf(connectionId) !== contextKey) {
          const attached = await attachToLive(
            contextKey,
            connectionId,
            agent,
            nextWorkingDir
          )
          if (attached || signal.aborted) return
        }

        lastActivityRef.current.set(contextKey, Date.now())
        noteOpened(contextKey)
        unseenConnectsRef.current.set(contextKey, { request, requestId })
        dispatch({
          type: "CONNECTION_CREATED",
          contextKey,
          connectionId,
          agentType: agent,
          agentInstance: source,
          workingDir: nextWorkingDir,
        })
        // The entry speaks for itself from here: with the marker still up, one
        // that fails while its snapshot loads would read as still connecting.
        setConnectPending(contextKey, null)

        // Subscribe-with-Snapshot path. When the active transport supports
        // the attach protocol (currently web mode), the per-connection WS
        // stream delivers snapshot + replay + live events atomically — no
        // separate snapshot HTTP fetch, no reverse-map, no unmapped buffer.
        // Returns null on transports without attach support; we fall
        // through to the legacy snapshot+global-listener path below.
        const attachSub = setupAttachSubscription(
          contextKey,
          connectionId,
          undefined
        )
        if (attachSub) {
          // Done — the EventStream handles snapshot, replay, live events,
          // and reconnect entirely in-band over the same WS.
        } else {
          // Legacy path (Tauri desktop, RemoteDesktop): same flow as
          // before Phase 3. Awaits snapshot HTTP first, then registers
          // reverseMap, then drains any envelopes that arrived on the
          // global listener while the snapshot was in flight.
          let snapshotPatch:
            | import("@/lib/snapshot-denormalize").SnapshotPatch
            | null = null
          try {
            const snapshot = await acpGetSessionSnapshot(connectionId)
            if (snapshot) {
              snapshotPatch = denormalizeSnapshot(snapshot)
            }
          } catch (e: unknown) {
            console.warn(
              "[acp-context] snapshot fetch failed for",
              connectionId,
              e
            )
          }
          // Teardown race, same guard `attachToLive` applies: the tab may
          // have been disconnected (entry removed) or replaced while the
          // snapshot was in flight. Hydrating or routing past that point would
          // install a route for a contextKey with no entry — a bare route that
          // nothing releases and that makes every later liveness/ownership
          // question about this connection answer from a surface that is gone.
          if (
            storeRef.current.connections.get(contextKey)?.connectionId !==
            connectionId
          ) {
            return
          }

          if (snapshotPatch) {
            dispatch({
              type: "HYDRATE_FROM_SNAPSHOT",
              contextKey,
              patch: presentSnapshotPatchRef.current(contextKey, snapshotPatch),
            })
            // Recover delegation bindings from the snapshot here too. On
            // Tauri the firehose also delivers the events (so this is an
            // idempotent no-op), but it keeps RemoteDesktop and the legacy
            // path symmetric with the attach path above.
            seedDelegationsFromSnapshot(
              snapshotPatch.connectionId,
              snapshotPatch.activeDelegations,
              snapshotPatch.eventSeq
            )
          }

          bindConnectionRoute(connectionId, contextKey)

          const buffered = consumeBufferedEvents(connectionId)
          if (buffered.length > 0) {
            for (const event of buffered) {
              applyMappedEnvelope(contextKey, event)
            }
          }
        }
      } catch (err) {
        // Stopped: nobody waits for this one, and it must not report a failure
        // over whatever its surface does next.
        if (signal.aborted) return
        // Refused for what it runs on: the composer says so, and offers the
        // others.
        const isAboutSource = parseSourceError(err) !== null
        if (!isAboutSource && !isAlertedError(err)) {
          const message = toErrorMessage(err)
          // Off the desktop the answer is all this client learns: the
          // connection ended before it could follow its events. A reason the
          // server knows by a code reads as that code's event does.
          const code = connectErrorCode(err)
          const agentLabel = getAgentLabel(agent)
          const loadFailure = isSessionLoadFailure(code)
            ? presentLoadFailure(code, message, sessionId, agent)
            : null
          const notInstalled = message.includes("is not installed")
          let told: string
          // Not installed: an install prompt with a direct "Open Agent
          // Settings" action, a whole headline on its own.
          //
          // INVARIANT: `AcpError::SdkNotInstalled` renders its payload
          // unchanged, and its producers in codeg-acp (`commands::acp`'s
          // `verify_agent_installed`, `acp::connection::launch`'s
          // `build_agent` and `drivers::runtime`) format the message with
          // the literal English substring "is not installed". Do NOT
          // translate those format strings — this branch matches on them as
          // a stable identifier, since `AcpError::Serialize` flattens to a
          // bare message string and does not expose the error `code` for
          // synchronous Tauri command rejections.
          if (notInstalled) {
            told = t("blocked.sdkMissing", { agent: agentLabel })
            publishConnectError({
              agentType: agent,
              title: told,
              detail: null,
              opensAgentSettings: true,
            })
          } else if (
            loadFailure &&
            storeRef.current.connections.has(contextKey)
          ) {
            // The banner over the conversation says it, and only the banner.
            told = loadFailure.message
            dispatch({ type: "ACP_LOAD_ERROR", contextKey, ...loadFailure })
          } else {
            const { route, text, reason } = presentBackendError(
              code,
              message,
              null,
              agentLabel,
              agent
            )
            told = loadFailure?.message ?? text
            publishConnectError({
              agentType: agent,
              // A line that leaves the agent's own words out has them under
              // it, as the event's notification does.
              title: reason
                ? told
                : t("connectFailedTitle", { agent: agentLabel }),
              detail: reason ?? told,
              opensAgentSettings: route.opensAgentSettings ?? false,
              ...(loadFailure ? { loadFailure } : {}),
            })
          }
          // The composer repeats what this rejects with.
          if (code !== null || notInstalled) throw createAlertedError(told)
        }
        throw err
      } finally {
        connectingKeysRef.current.delete(contextKey)
        setConnectPending(
          contextKey,
          startedBySendRef.current.get(contextKey) ?? null
        )
        const settledWaiters = connectSettledWaitersRef.current.get(contextKey)
        if (settledWaiters) {
          connectSettledWaitersRef.current.delete(contextKey)
          for (const resolveWaiter of settledWaiters) resolveWaiter()
        }
        const pendingRequest = pendingConnectRequestsRef.current.get(contextKey)
        if (pendingRequest) {
          pendingConnectRequestsRef.current.delete(contextKey)
          // A same-parameter pending request is normally a duplicate of the
          // connection THIS call just established, so it is dropped. A STOPPED
          // call established nothing, though, and the queued request is then
          // the only one left to run. Dropping it there is how `reapplyConfig`
          // (and a fast close/reopen of the same key) ended up with no
          // connection at all while still reporting success.
          if (signal.aborted) {
            const attempt = connectAttemptsRef.current.get(contextKey)
            queueMicrotask(() => {
              // Not over something the surface asked for since.
              if (connectAttemptsRef.current.get(contextKey) !== attempt) return
              connectRef
                .current?.(
                  contextKey,
                  pendingRequest.agentType,
                  pendingRequest.workingDir,
                  pendingRequest.sessionId,
                  pendingRequest.conversationId,
                  ...sourceArgument(pendingRequest.agentInstance)
                )
                .catch(() => {})
            })
          }
        }
      }
    },
    [
      applyMappedEnvelope,
      attachToLive,
      bindConnectionRoute,
      captureIdentityBeforeRemoval,
      consumeBufferedEvents,
      dispatch,
      flushAgentDeltas,
      heldOpenKeys,
      isConnectionLiveOnBackend,
      isConnectionReferencedLocally,
      localOwnerKeyOf,
      lookUpConversation,
      markConnectionGone,
      noteOpened,
      notifyConnectError,
      presentBackendError,
      presentLoadFailure,
      releaseConnectionRoute,
      rememberResolvedIdentity,
      resolveConnectBlockState,
      seedDelegationsFromSnapshot,
      setConnectError,
      setConnectPending,
      setupAttachSubscription,
      t,
      teardownAttachSubscription,
      waitForListenerReady,
    ]
  )

  const disconnect = useCallback(
    async (contextKey: string, onlyIfIdle = false): Promise<boolean> => {
      pendingConnectRequestsRef.current.delete(contextKey)
      // Whatever the surface does next — close, switch agent, reconnect — the
      // last attempt's failure no longer describes it.
      setConnectError(contextKey, null)
      // An in-flight connect() must abandon its result whether or not it has
      // already put an entry in the store. It awaits several times after that
      // point (liveness probe, discovery, acpConnect), and each of those
      // resumption points re-checks its signal — so stopping only the
      // no-entry case let a mid-flight connect resurrect a surface the caller
      // had just closed: re-attaching a viewer, or spawning an agent for a tab
      // that is gone.
      connectingKeysRef.current.get(contextKey)?.stop.abort()
      followingRef.current.get(contextKey)?.stop.abort()
      unseenConnectsRef.current.delete(contextKey)
      openedRef.current.delete(contextKey)
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn) {
        return true
      }
      // Before the toasts below: handed off, the connection goes on.
      if (
        onlyIfIdle &&
        !conn.isViewer &&
        handOffConnection(contextKey, conn.connectionId)
      ) {
        return true
      }
      // The connection's failure toasts are over once it is torn down (the
      // owner letting go kills the agent) or no surface is left on it — not
      // while a viewer closes and another surface still shows it.
      const connectionStillShown = Array.from(
        storeRef.current.connections
      ).some(
        ([key, other]) =>
          key !== contextKey && other.connectionId === conn.connectionId
      )
      if (!conn.isViewer || !connectionStillShown) {
        retireTurnFailures(conn.connectionId)
      }
      // Before either branch drops the entry: an explicit teardown is also how
      // a `reconnect` starts, and the session it resumes may only ever have
      // been known to the entry (cold attach hydrates it from the snapshot,
      // never from a replayed `session_started`).
      captureIdentityBeforeRemoval(contextKey)
      if (conn.isViewer) {
        // Viewer teardown: drop our read-only attachment WITHOUT
        // `acpDisconnect` — the backend connection belongs to another client,
        // and disconnecting it would kill the owner's agent mid-turn. Mirrors
        // detachDelegationChild. The owner's own disconnect / the idle sweep
        // governs the connection's real lifetime.
        teardownAttachSubscription(contextKey)
        releaseConnectionRoute(conn.connectionId, contextKey)
        pendingUnmappedEventsRef.current.delete(conn.connectionId)
        lastActivityRef.current.delete(contextKey)
        dispatch({ type: "CONNECTION_REMOVED", contextKey })
        return true
      }
      // A failed backend teardown must not strand the local entry: propagating
      // would leak the attach subscription and leave an entry that makes the
      // next `connect()` take its "already connected" fast path, which is
      // exactly the dead session a user-driven `reconnect` has to rebuild. So
      // the local release below is unconditional — the same policy the idle
      // sweep and connect()'s own re-spawn teardown already apply.
      //
      // The OUTCOME still has to be honest, though. "Already gone" is a real
      // teardown (another window reaped it, the agent died, the backend
      // restarted); anything else may have left the agent process running, and
      // a caller that announces "restarted" on one of those would be wrong —
      // the follow-up connect can re-attach to the process it believed it had
      // replaced. Report which happened and let the caller decide.
      let tornDown = true
      const ending = (
        onlyIfIdle
          ? acpDisconnect(conn.connectionId, true)
          : acpDisconnect(conn.connectionId)
      ).catch((error: unknown) => {
        if (isConnectionGoneError(error)) return
        console.warn("[Acp] backend teardown failed, releasing locally:", error)
        tornDown = false
      })
      endingRef.current.set(contextKey, ending)
      const released = await ending
      if (endingRef.current.get(contextKey) === ending) {
        endingRef.current.delete(contextKey)
      }
      if (released === false) return false
      releaseConnectionRoute(conn.connectionId, contextKey)
      teardownAttachSubscription(contextKey)
      lastActivityRef.current.delete(contextKey)
      pendingUnmappedEventsRef.current.delete(conn.connectionId)
      dispatch({ type: "CONNECTION_REMOVED", contextKey })
      return tornDown
    },
    [
      captureIdentityBeforeRemoval,
      dispatch,
      handOffConnection,
      releaseConnectionRoute,
      retireTurnFailures,
      setConnectError,
      teardownAttachSubscription,
    ]
  )

  // Lifecycle release for a surface that vanished on its own — currently the
  // preview tab replaced by the next single-click in the sidebar. `disconnect`
  // stays unconditional because its other callers express user INTENT (agent
  // switch, restart-to-apply, an explicit close); this one must not destroy
  // work nobody asked to stop. Same policy as the unmount cleanup
  // (`shouldDisconnectOnUnmount`): a busy owner keeps running and the idle
  // sweep reclaims it once its turn / background work settles — it is no
  // longer in `openTabKeys`, so nothing else keeps it alive.
  const disconnectIfIdle = useCallback(
    async (contextKey: string) => {
      const conn = storeRef.current.connections.get(contextKey)
      // Owners only: a viewer's disconnect just detaches (it never
      // acpDisconnects), and leaving one attached would leak its subscription
      // — the idle sweep skips viewers.
      if (conn && !conn.isViewer && isConnectionBusy(conn)) return
      await disconnect(contextKey, true)
    },
    [disconnect]
  )

  const reapplyConfig = useCallback(
    async (contextKey: string): Promise<boolean> => {
      const conn = storeRef.current.connections.get(contextKey)
      // Viewers / delegation children don't own the backend process — restarting
      // would kill another client's (or the broker's) agent. The banner hides
      // its restart button for them, but guard here too. Return false so the
      // caller doesn't show a false "applied" confirmation on this no-op.
      if (!conn || conn.isViewer || conn.isDelegationChild) return false
      // Capture identity BEFORE teardown. `sessionId` is what makes the new
      // process resume this conversation (session/load) rather than start fresh.
      const { agentType, workingDir, sessionId } = conn
      const source = sourceToReopen(conn)
      const conversationId =
        lastConnectParamsRef.current.get(contextKey)?.conversationId
      const tornDown = await disconnect(contextKey)
      await connect(
        contextKey,
        agentType,
        workingDir ?? undefined,
        sessionId ?? undefined,
        conversationId,
        source
      )
      // Reconnect regardless — the user is left with a working connection
      // either way — but an unconfirmed teardown means the old process may
      // still be alive and holding the OLD config, and `connect()` can land
      // right back on it. Returning false keeps the caller from showing an
      // "applied" confirmation it can't stand behind.
      return tornDown
    },
    [connect, disconnect]
  )

  const getReconnectInfo = useCallback(
    (contextKey: string) => {
      const request = resolveReconnectRequest(contextKey)
      if (!request) return null
      return {
        agentType: request.agentType,
        workingDir: request.workingDir ?? null,
        sessionId: request.sessionId ?? null,
      }
    },
    [resolveReconnectRequest]
  )

  // Settle-point for an in-flight connect() on a key. Resolves `true` once that
  // connect finishes (immediately when nothing is connecting), `false` if it
  // has not answered within the timeout — a connect whose IPC never settles
  // must not hold the caller forever.
  const waitForConnectSettled = useCallback(
    (contextKey: string): Promise<boolean> => {
      if (!connectingKeysRef.current.has(contextKey))
        return Promise.resolve(true)
      return new Promise<boolean>((resolve) => {
        const onSettled = () => {
          clearTimeout(timer)
          resolve(true)
        }
        const timer = setTimeout(() => {
          // Drop our resolver so the abandoned wait can't accumulate on a key
          // that keeps failing to settle — including the key itself once the
          // last waiter gives up, since a connect that never answers would
          // otherwise leave the empty list behind for good.
          const waiters = connectSettledWaitersRef.current.get(contextKey)
          const at = waiters?.indexOf(onSettled) ?? -1
          if (waiters && at >= 0) waiters.splice(at, 1)
          if (waiters?.length === 0) {
            connectSettledWaitersRef.current.delete(contextKey)
          }
          resolve(false)
        }, CONNECT_SETTLE_WAIT_TIMEOUT_MS)
        const waiters = connectSettledWaitersRef.current.get(contextKey)
        if (waiters) waiters.push(onSettled)
        else connectSettledWaitersRef.current.set(contextKey, [onSettled])
      })
    },
    []
  )

  /**
   * Go along with a conversation that goes on at another connection, as it does
   * when it moves to another agent: look up which one is live for it now, and
   * have the surface at `contextKey` show that one in place of `left`, as the
   * owner or the viewer it was. What was the old connection's (its modes,
   * options, commands, usage and requests) goes with it, and the entry is never
   * without a connection in between. With none live, the conversation is opened
   * again as after any connection that is gone.
   *
   * `left` is `null` for a surface that had none: it attaches where one is
   * live now, as the owner if its own message started that one, and stays as it
   * is otherwise. A connect under way there finds out by itself, unless it
   * fails.
   */
  const follow = useCallback(
    (contextKey: string, left: string | null): Promise<void> => {
      const running = followingRef.current.get(contextKey)
      // Whoever only heard that the conversation changed adds nothing to that.
      if (running && (left === null || running.left === left)) {
        return running.done
      }
      running?.stop.abort()
      const stop = new AbortController()
      const { signal } = stop
      // The entry to replace, `null` where there is none; `undefined` once the
      // surface has let go of it, or has another.
      const standing = (): ConnectionState | null | undefined => {
        const conn = storeRef.current.connections.get(contextKey)
        if (signal.aborted || conn?.isDelegationChild) return undefined
        const ended =
          !conn || conn.status === "disconnected" || conn.status === "error"
        if (ended && connectingKeysRef.current.has(contextKey)) return undefined
        if (left === null) return ended ? (conn ?? null) : undefined
        return conn?.connectionId === left ? conn : undefined
      }
      const goAlong = async () => {
        while (left === null && connectingKeysRef.current.has(contextKey)) {
          if (!(await waitForConnectSettled(contextKey))) return
        }
        const before = standing()
        if (before === undefined) return
        const remembered = lastConnectParamsRef.current.get(contextKey)
        const row = remembered ? rowOf(remembered) : null
        const agentBefore = before?.agentType ?? remembered?.agentType
        const found =
          row !== null && agentBefore
            ? await lookUpConversation(row, undefined, agentBefore, signal)
            : null
        const conn = standing()
        if (conn === undefined) return
        const next = found?.connection_id ?? null
        const agentType = found?.agent_type ?? agentBefore
        if (next === null || next === left || !agentType) {
          followingRef.current.delete(contextKey)
          if (left !== null) connectionLost(contextKey, left)
          return
        }
        if (conn) {
          // Land what the intake is still coalescing while the connection it
          // came from still has its entry.
          flushAgentDeltas(contextKey)
          teardownAttachSubscription(contextKey)
          releaseConnectionRoute(conn.connectionId, contextKey)
          pendingUnmappedEventsRef.current.delete(conn.connectionId)
          retireTurnFailures(conn.connectionId)
        }
        // The session was the old connection's, too.
        rememberResolvedIdentity(contextKey, {
          agentType,
          sessionId: undefined,
        })
        setConnectError(contextKey, null)
        const attached = await attachToLive(
          contextKey,
          next,
          agentType,
          conn?.workingDir ?? remembered?.workingDir ?? null,
          left === null ? undefined : conn?.isViewer
        )
        if (!attached && left !== null) reopenShown(contextKey)
      }
      const done: Promise<void> = goAlong().finally(() => {
        if (followingRef.current.get(contextKey)?.stop === stop) {
          followingRef.current.delete(contextKey)
        }
      })
      followingRef.current.set(contextKey, { left, stop, done })
      return done
    },
    [
      attachToLive,
      connectionLost,
      flushAgentDeltas,
      lookUpConversation,
      releaseConnectionRoute,
      rememberResolvedIdentity,
      reopenShown,
      retireTurnFailures,
      setConnectError,
      teardownAttachSubscription,
      waitForConnectSettled,
    ]
  )

  const reconnect = useCallback(
    async (contextKey: string): Promise<boolean> => {
      // A connect() already in flight would SWALLOW this one: connect() parks a
      // same-parameter request as pending and its `finally` discards it as a
      // duplicate, so the button would spin once and change nothing — with no
      // store entry yet, the teardown below wouldn't run either. Wait for the
      // attempt to settle and then rebuild: the user asked for a new
      // connection, not to join whatever is already running (they typically
      // click precisely BECAUSE the connecting state is stuck).
      //
      // Bounded rather than looped-to-clear: a key that keeps reconnecting on
      // its own must not hang the button forever, and one more contending
      // connect is what connectingKeysRef already exists to serialise.
      //
      // Each wait is also time-bounded, because the connect this one is stuck
      // behind may never answer at all (one asked over a network ends as soon
      // as it is stopped). Rebuilding anyway would be worse than
      // useless — connect() would park it as a duplicate and drop it — so give
      // up and hand the button back instead of spinning on a wedged IPC.
      for (let i = 0; i < MAX_RECONNECT_SETTLE_WAITS; i++) {
        const inFlight = connectingKeysRef.current.get(contextKey)
        if (!inFlight) break
        // What waits behind it is what this rebuilds.
        pendingConnectRequestsRef.current.delete(contextKey)
        inFlight.stop.abort()
        if (!(await waitForConnectSettled(contextKey))) return false
      }
      // Resolved AFTER the wait: the connect we just waited on may have minted
      // the sessionId that makes this a resume rather than a fresh session.
      const request = resolveReconnectRequest(contextKey)
      if (!request) return false
      // Tear down first even though connect() would: its "same params, still
      // alive → no-op" fast path would otherwise swallow the whole thing, and
      // this button exists precisely to rebuild a connection whose params did
      // NOT change. `disconnect` detaches viewers without killing the owner's
      // agent, so this stays safe for them too.
      //
      // An unconfirmed teardown is deliberately NOT fatal here: the local entry
      // is released either way, and refusing to reconnect would strand the user
      // on the dead connection this button exists to replace.
      if (storeRef.current.connections.has(contextKey)) {
        await disconnect(contextKey)
      }
      await connect(
        contextKey,
        request.agentType,
        request.workingDir,
        request.sessionId,
        request.conversationId,
        ...sourceArgument(request.agentInstance)
      )
      return true
    },
    [connect, disconnect, resolveReconnectRequest, waitForConnectSettled]
  )

  // Synced in a layout effect rather than during render. Every reader runs
  // after the commit: `connectRef` from a connect() `finally` (async, so past
  // any awaiting), `reconnectRef` from a toast's Retry click.
  useLayoutEffect(() => {
    connectRef.current = connect
    reconnectRef.current = reconnect
    followRef.current = follow
  })

  // A message can take a conversation to another agent where nothing was open,
  // as the one it was with can't be started any more. No connection tells of
  // the new one then, only the conversation itself; and what that agent asks
  // before it takes the message is asked there.
  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | null = null
    void subscribe<{ conversation_id: number }>(
      CONVERSATION_SOURCE_CHANGED_EVENT,
      ({ conversation_id }) => {
        for (const [key, request] of lastConnectParamsRef.current) {
          if (
            rowOf(request) === conversation_id &&
            storeRef.current.keyListeners.has(key)
          ) {
            void followRef.current?.(key, null)
          }
        }
      }
    ).then(
      (stop) => {
        if (disposed) stop()
        else unlisten = stop
      },
      () => {}
    )
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [])

  const dismissConfigStale = useCallback(
    (contextKey: string) => {
      dispatch({ type: "DISMISS_CONFIG_STALE", contextKey })
    },
    [dispatch]
  )

  const dismissSessionFailuresAction = useCallback(
    (contextKey: string, ids: string[]) => {
      dispatch({ type: "DISMISS_SESSION_FAILURES", contextKey, ids })
    },
    [dispatch]
  )

  const disconnectAll = useCallback(async () => {
    const promises: Promise<void>[] = []
    cancelAllHydrationEchoes()
    pendingConnectRequestsRef.current.clear()
    for (const { stop } of connectingKeysRef.current.values()) stop.abort()
    for (const { stop } of followingRef.current.values()) stop.abort()
    unseenConnectsRef.current.clear()
    openedRef.current.clear()
    for (const [contextKey, conn] of storeRef.current.connections) {
      // Viewers attach to a connection another client owns — detach our
      // read-only subscription but never acpDisconnect (that would kill the
      // owner's agent). Owners are torn down normally.
      if (!conn.isViewer) {
        promises.push(acpDisconnect(conn.connectionId).catch(() => {}))
      }
      teardownAttachSubscription(contextKey)
      pendingUnmappedEventsRef.current.delete(conn.connectionId)
    }
    // Every entry is about to be dropped (REMOVE_ALL below), so drop every
    // route with them — including any held by a surface whose entry this loop
    // didn't visit.
    reverseMapRef.current.clear()
    lastActivityRef.current.clear()
    // Context keys are reused across backends: a connect failure recorded for
    // one must not greet whatever session reuses its key.
    for (const key of Array.from(storeRef.current.connectErrors.keys())) {
      setConnectError(key, null)
    }
    // Same reuse hazard: remembered connect params must not let a reconnect
    // resurrect the previous backend's session under a recycled key.
    lastConnectParamsRef.current.clear()
    for (const connectionId of Array.from(turnFailuresRef.current.keys())) {
      retireTurnFailures(connectionId)
    }
    rekeyGenerationRef.current.clear()
    await Promise.all(promises)
    dispatch({ type: "REMOVE_ALL" })
  }, [
    cancelAllHydrationEchoes,
    dispatch,
    retireTurnFailures,
    setConnectError,
    teardownAttachSubscription,
  ])

  // The newest setter still in flight per connection (two views can share
  // one) and selector. A
  // setter's IPC returns once its command is enqueued on the connection, and
  // the prompt goes through the same queue — so a prompt issued after the
  // newest pick of every selector was enqueued runs with what the composer
  // showed (codeg#1179). Only the NEWEST per selector is waited for: waiting
  // for a superseded one too would hold the prompt until that stale request
  // landed. Setters are issued at once, as before; the row records whatever
  // the session ends up running with.
  const inflightSettersRef = useRef(
    new Map<string, Map<string, Promise<unknown>>>()
  )
  const trackSetter = useCallback(
    <T,>(connectionId: string, selector: string, p: Promise<T>): Promise<T> => {
      const inflight = inflightSettersRef.current
      let bySelector = inflight.get(connectionId)
      if (!bySelector) {
        bySelector = new Map()
        inflight.set(connectionId, bySelector)
      }
      const tracked = Promise.resolve(p).finally(() => {
        const cur = inflight.get(connectionId)
        if (cur?.get(selector) === tracked) cur.delete(selector)
        if (cur && cur.size === 0) inflight.delete(connectionId)
      })
      bySelector.set(selector, tracked)
      return tracked
    },
    []
  )

  /**
   * Send a message that takes its conversation to another agent where the one
   * it was with isn't running: it goes out by the conversation alone, which
   * then has a connection of its own to show. That is there before the message
   * is out (see `follow`), as the agent may ask something first.
   */
  const sendWithoutConnection = useCallback(
    async (
      contextKey: string,
      blocks: PromptInputBlock[],
      opts: PromptSendRequest & {
        conversationId: number
        goesTo: AgentType
        workingDir?: string
        onDispatch?: () => void
        watch?: PromptSendWatch
      }
    ) => {
      const { conversationId, goesTo, watch } = opts
      let request = lastConnectParamsRef.current.get(contextKey)
      if (!request || rowOf(request) !== conversationId) {
        // Nothing was opened for it here. `follow` finds the surface by this.
        const { workingDir } = opts
        request = { agentType: goesTo, workingDir, conversationId }
        lastConnectParamsRef.current.set(contextKey, request)
      }
      const comingUp: ConnectPendingInfo = {
        agentType: goesTo,
        workingDir: request.workingDir ?? null,
      }
      startedBySendRef.current.set(contextKey, comingUp)
      setConnectPending(contextKey, comingUp)
      try {
        const send = promptSendArgs(blocks, opts)
        opts.onDispatch?.()
        admittedOrThrow(
          await acpPromptOutcome(
            null,
            send.blocks,
            { ...send.options, watch },
            { timeoutMs: SWITCH_ANSWER_TIMEOUT_MS }
          )
        )
        await follow(contextKey, null)
      } finally {
        startedBySendRef.current.delete(contextKey)
        if (!connectingKeysRef.current.has(contextKey)) {
          setConnectPending(contextKey, null)
        }
      }
    },
    [follow, setConnectPending]
  )

  const sendPrompt = useCallback(
    async (
      contextKey: string,
      blocks: PromptInputBlock[],
      opts?: {
        folderId?: number | null
        conversationId?: number | null
        clientMessageId?: string | null
        rewind?: PromptRewindTarget | null
        promptHandle?: PromptHandle | null
        /** Goes out only if nobody has continued the cut-off turn yet. */
        continuesCutOff?: boolean
        goesTo?: AgentType | null
        workingDir?: string
        onDispatch?: () => void
        watch?: PromptSendWatch
      }
    ) => {
      // Cut-off taken synchronously: only the settings already being set. One
      // that a newer pick took the place of ends there, and that one counts.
      const settingOn =
        storeRef.current.connections.get(contextKey)?.connectionId ?? ""
      const setting = new Map(inflightSettersRef.current.get(settingOn))
      let notTaken = false
      while (setting.size > 0) {
        const asked = [...setting]
        const answers = await Promise.allSettled(setting.values())
        const now = inflightSettersRef.current.get(settingOn)
        asked.forEach(([selector, done], index) => {
          const newer = now?.get(selector)
          if (newer && newer !== done) {
            setting.set(selector, newer)
            return
          }
          setting.delete(selector)
          const answer = answers[index]
          if (answer.status === "fulfilled" && answer.value === false) {
            notTaken = true
          }
        })
      }
      const conn = storeRef.current.connections.get(contextKey)
      const ended =
        !conn || conn.status === "disconnected" || conn.status === "error"
      if (ended && opts?.goesTo && opts.conversationId) {
        await sendWithoutConnection(contextKey, blocks, {
          ...opts,
          conversationId: opts.conversationId,
          goesTo: opts.goesTo,
        })
        return true
      }
      // Resolves whether the prompt went out: `false` when there is no
      // connection to send it on (a reconnect removed it meanwhile).
      if (!conn) {
        // An edited message must know it did not go out: its caller would
        // otherwise cut the view for a rewind that never happened.
        if (opts?.rewind) throw new Error("The connection is gone; try again")
        return false
      }
      // A turn ran that isn't known here yet, so a setting it was to go out
      // with isn't set: it waits for that, as one the turn itself refuses.
      if (notTaken && !ended && !opts?.goesTo) throw new TurnBusyError()
      lastActivityRef.current.set(contextKey, Date.now())
      // `acpPrompt`'s contract (rejections included), plus the held prompt
      // a rerouted send carries (`heldPromptOf`) and a handle to send.
      const send = promptSendArgs(blocks, opts)
      const options = { ...send.options, watch: opts?.watch }
      const call = opts?.goesTo
        ? { timeoutMs: SWITCH_ANSWER_TIMEOUT_MS }
        : undefined
      const sendOn = async (connectionId: string) =>
        admittedOrThrow(
          await acpPromptOutcome(connectionId, send.blocks, options, call)
        )
      try {
        opts?.onDispatch?.()
        await sendOn(conn.connectionId)
      } catch (e) {
        if (asConnectionReplacedError(e)) {
          // Certainly not sent: once more, where the conversation went.
          await follow(contextKey, conn.connectionId)
          const next = storeRef.current.connections.get(contextKey)
          if (!next || next.connectionId === conn.connectionId) throw e
          await sendOn(next.connectionId)
          return true
        }
        // Same reasoning as `cancel`: the backend disowning this id proves the
        // local state is stale. Settle it (the caller still gets the error and
        // surfaces its toast / rolls back its optimistic turn) so the composer
        // doesn't keep sending into a connection that no longer exists.
        if (isConnectionGoneError(e)) {
          connectionLost(contextKey, conn.connectionId)
        }
        throw e
      }
      return true
    },
    [connectionLost, follow, sendWithoutConnection]
  )

  // Never writes the new-conversation default: this mostly runs as a send's
  // catch-up for the composer's mode, and the default is the draft
  // surfaces' to write at pick time (codeg#1179).
  const setMode = useCallback(
    async (contextKey: string, modeId: string) => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn) return
      lastActivityRef.current.set(contextKey, Date.now())
      try {
        await trackSetter(
          conn.connectionId,
          "mode",
          acpSetMode(conn.connectionId, modeId)
        )
      } catch (e) {
        if (!asConnectionReplacedError(e)) throw e
        // It was for the agent the conversation left.
        await follow(contextKey, conn.connectionId)
      }
    },
    [follow, trackSetter]
  )

  // The pick of each option that is being asked for, by connection and option.
  const askedPicksRef = useRef(new Map<string, AbortController>())
  const setConfigOption = useCallback(
    async (
      contextKey: string,
      configId: string,
      valueId: string,
      opts?: { saveAsDefault?: boolean }
    ): Promise<PickTaken> => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn) return false
      dispatch({
        type: "CONFIG_OPTION_CHANGED",
        contextKey,
        configId,
        valueId,
      })
      // Only an explicit pick in a draft becomes the new-conversation
      // default; an existing conversation's pick is stored on its own row by
      // the backend.
      if (opts?.saveAsDefault) {
        saveConfigPreference(conn.agentType, configId, valueId)
      }
      lastActivityRef.current.set(contextKey, Date.now())
      // Asked for until it is answered: given up on, a message that waits for
      // it would go out on the settings before. The same pick twice is one, but
      // not over a newer pick of the option, which ends the asking for this.
      const pickKey = `${conn.connectionId}:${configId}`
      askedPicksRef.current.get(pickKey)?.abort()
      const asking = new AbortController()
      askedPicksRef.current.set(pickKey, asking)
      const restore = () => {
        const cur = storeRef.current.connections.get(contextKey)
        if (cur?.connectionId === conn.connectionId) {
          dispatch({ type: "CONFIG_OPTIONS_RESTORED", contextKey })
        }
      }
      try {
        const taken = await trackSetter(
          conn.connectionId,
          `config:${configId}`,
          acpSetConfigOption(conn.connectionId, configId, valueId, {
            untilAnswered: true,
            timeoutMs: CONNECT_QUESTION_TIMEOUT_MS,
            signal: asking.signal,
          })
        )
        if (asking.signal.aborted) return "replaced"
        if (taken === false) {
          restore()
          return "later"
        }
      } catch (e) {
        if (asking.signal.aborted) return "replaced"
        restore()
        if (asConnectionReplacedError(e)) {
          void follow(contextKey, conn.connectionId)
          return false
        }
        // As in `sendPrompt`: the backend disowning the id settles the state.
        if (!isConnectionGoneError(e)) throw e
        connectionLost(contextKey, conn.connectionId)
        return false
      } finally {
        if (askedPicksRef.current.get(pickKey) === asking) {
          askedPicksRef.current.delete(pickKey)
        }
      }
      return true
    },
    [connectionLost, dispatch, follow, trackSetter]
  )

  const setComposerMode = useCallback(
    async (
      contextKey: string,
      modeId: string | null,
      opts?: { initial?: boolean }
    ): Promise<boolean> => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn) return false
      const previous = conn.composerModeId ?? null
      dispatch({ type: "COMPOSER_MODE_CHANGED", contextKey, modeId })
      lastActivityRef.current.set(contextKey, Date.now())
      const rollback = () => {
        const cur = storeRef.current.connections.get(contextKey)
        if (
          cur?.connectionId === conn.connectionId &&
          (cur.composerModeId ?? null) === modeId
        ) {
          dispatch({
            type: "COMPOSER_MODE_CHANGED",
            contextKey,
            modeId: previous,
          })
        }
      }
      try {
        const applied = await acpSetComposerMode(
          conn.connectionId,
          modeId,
          opts?.initial ?? false
        )
        if (!applied) rollback()
        return applied
      } catch (e) {
        rollback()
        if (!asConnectionReplacedError(e)) throw e
        void follow(contextKey, conn.connectionId)
        return false
      }
    },
    [dispatch, follow]
  )

  // First-send locks by contextKey (survives a canvas card replacement).
  const firstSendTokenRef = useRef(new Map<string, number>())
  const firstSendSeqRef = useRef(0)
  const beginFirstSend = useCallback(
    (contextKey: string) => {
      firstSendSeqRef.current += 1
      const token = firstSendSeqRef.current
      firstSendTokenRef.current.set(contextKey, token)
      dispatch({ type: "SELECTORS_LOCKED", contextKey, locked: true })
      return token
    },
    [dispatch]
  )
  const releaseFirstSend = useCallback(
    (contextKey: string, token: number) => {
      if (firstSendTokenRef.current.get(contextKey) !== token) return
      firstSendTokenRef.current.delete(contextKey)
      dispatch({ type: "SELECTORS_LOCKED", contextKey, locked: false })
    },
    [dispatch]
  )

  const cancel = useCallback(
    async (contextKey: string) => {
      const conn = storeRef.current.connections.get(contextKey)
      if (!conn) return
      try {
        await acpCancel(conn.connectionId)
      } catch (e) {
        // Pressing Stop on a connection the backend no longer has is the
        // clearest evidence that this entry's terminal event went missing —
        // and, before this, the point where the bug became visible: the
        // rejection was logged to the console and the button just did nothing,
        // forever. Settle the state instead so the UI leaves "responding" and
        // connects again.
        if (isConnectionGoneError(e)) {
          connectionLost(contextKey, conn.connectionId)
          return
        }
        if (!asConnectionReplacedError(e)) throw e
        // What is to stop runs where the conversation went.
        await follow(contextKey, conn.connectionId)
        const next = storeRef.current.connections.get(contextKey)
        if (next && next.connectionId !== conn.connectionId) {
          await acpCancel(next.connectionId)
        }
      }
    },
    [connectionLost, follow]
  )

  const goalControl = useCallback(
    async (contextKey: string, connectionId: string, action: GoalAction) => {
      const conn = storeRef.current.connections.get(contextKey)
      if (conn?.connectionId !== connectionId) return
      // Settled once the agent has done it or refused: the card's button waits
      // for that. How the goal stands then comes with the transcript, and why
      // it was refused with the backend's recoverable Error event — so log here
      // and don't rethrow.
      try {
        lastActivityRef.current.set(contextKey, Date.now())
        await acpGoalControl(connectionId, action)
      } catch (e) {
        console.error("[AcpConnections] goalControl failed:", e)
      }
    },
    []
  )

  const attachDelegationChild = useCallback(
    (args: {
      connectionId: string
      parentConnectionId: string
      parentToolUseId: string
      agentType: AgentType
      hydrate?: boolean
    }) => {
      const {
        connectionId,
        parentConnectionId,
        parentToolUseId,
        agentType,
        hydrate,
      } = args
      const existing = storeRef.current.connections.get(connectionId)
      if (
        existing &&
        existing.isDelegationChild &&
        existing.connectionId === connectionId
      ) {
        // Already attached; just refresh activity so the idle sweep
        // doesn't trip on a duplicate delegation_started event.
        lastActivityRef.current.set(connectionId, Date.now())
        return
      }
      dispatch({
        type: "DELEGATION_CHILD_ATTACH",
        contextKey: connectionId,
        connectionId,
        agentType,
        parentConnectionId,
        parentToolUseId,
      })
      lastActivityRef.current.set(connectionId, Date.now())

      const stream = getEventStream()
      if (stream) {
        // Web / remote transport: open a per-connection attach so the
        // child's snapshot + replay + live events flow through the
        // standard handlers. This is independent of any user-driven
        // tab attach because contextKey == connectionId for children.
        setupAttachSubscription(connectionId, connectionId, undefined)
        return
      }

      // Tauri desktop: the global acp://event listener routes by
      // reverseMap. Register the identity mapping and drain any
      // envelopes that arrived between the child's spawn and now.
      // ADDS a route rather than replacing one: the work-task transcript viewer
      // attaches the task's OWN connection through here, and a conversation tab
      // may be watching that same connection.
      const route = () => {
        bindConnectionRoute(connectionId, connectionId)
        for (const env of consumeBufferedEvents(connectionId)) {
          applyMappedEnvelope(connectionId, env)
        }
      }
      if (!hydrate) {
        route()
        return
      }
      // Mid-turn attach: the firehose carries only future events, so backfill
      // the turn already in flight from a snapshot FIRST, then route (same
      // order as `attachToLive` — anything that lands while the fetch is in
      // flight is kept, in the unmapped buffer or as an echo of another
      // surface's delivery, and deduped by seq once routed).
      const backlog = beginHydrationEchoes(connectionId, connectionId)
      void (async () => {
        let patch: import("@/lib/snapshot-denormalize").SnapshotPatch | null =
          null
        try {
          const snapshot = await Promise.race([
            acpGetSessionSnapshot(connectionId),
            backlog.cancelledSnapshot,
          ])
          if (snapshot && !backlog.cancelled)
            patch = denormalizeSnapshot(snapshot)
        } catch (e) {
          console.warn(
            "[acp-context] child snapshot fetch failed for",
            connectionId,
            e
          )
        }
        backlog.stop()
        if (backlog.cancelled) return
        // The viewer may have closed while the snapshot was in flight —
        // never hydrate or install routing for a detached child.
        const still = storeRef.current.connections.get(connectionId)
        if (!still?.isDelegationChild || still.connectionId !== connectionId) {
          return
        }
        if (patch) {
          dispatch({
            type: "HYDRATE_FROM_SNAPSHOT",
            contextKey: connectionId,
            patch: presentSnapshotPatchRef.current(connectionId, patch),
          })
          // Same recovery the other three snapshot consumers do
          // (`setupAttachSubscription.onSnapshot`, `attachToLive`,
          // `connect()`'s legacy branch): `delegation_started` is transient and
          // never replayed, so a viewer opening onto a turn that ALREADY
          // delegated (the work-task transcript dialog is the case) would
          // otherwise establish no binding — no agent icon/label, no child
          // sub-stream, no "待批准" badge on the sub-agent card. Idempotent
          // against any live event for the same `parent_tool_use_id`.
          seedDelegationsFromSnapshot(
            patch.connectionId,
            patch.activeDelegations,
            patch.eventSeq
          )
        }
        bindConnectionRoute(connectionId, connectionId)
        applyHydrationBacklog(connectionId, connectionId, backlog.echoes)
      })()
    },
    [
      applyHydrationBacklog,
      applyMappedEnvelope,
      beginHydrationEchoes,
      bindConnectionRoute,
      consumeBufferedEvents,
      dispatch,
      seedDelegationsFromSnapshot,
      setupAttachSubscription,
    ]
  )

  const detachDelegationChild = useCallback(
    (connectionId: string) => {
      const existing = storeRef.current.connections.get(connectionId)
      if (!existing || !existing.isDelegationChild) return
      teardownAttachSubscription(connectionId)
      // Release only THIS surface's route (contextKey === connectionId for a
      // child). Deleting the whole entry used to cut off a conversation tab
      // watching the same connection — closing the work-task transcript dialog
      // silently blinded the tab, which then sat on `prompting` forever.
      releaseConnectionRoute(connectionId, connectionId)
      pendingUnmappedEventsRef.current.delete(connectionId)
      lastActivityRef.current.delete(connectionId)
      dispatch({ type: "DELEGATION_CHILD_DETACH", contextKey: connectionId })
    },
    [dispatch, releaseConnectionRoute, teardownAttachSubscription]
  )

  const actions = useMemo<AcpActionsValue>(
    () => ({
      connect,
      disconnect,
      disconnectIfIdle,
      disconnectAll,
      sendPrompt,
      setMode,
      setConfigOption,
      setComposerMode,
      beginFirstSend,
      releaseFirstSend,
      cancel,
      goalControl,
      setActiveKey,
      releaseActiveKey,
      touchActivity,
      registerOpenTabKeys,
      registerLiveSurfaceKeys,
      bindTranscriptView,
      clearAcpLoadError,
      attachDelegationChild,
      detachDelegationChild,
      reapplyConfig,
      reconnect,
      getReconnectInfo,
      dismissConfigStale,
      dismissSessionFailures: dismissSessionFailuresAction,
      registerSessionFailureActions,
    }),
    [
      setComposerMode,
      beginFirstSend,
      releaseFirstSend,
      connect,
      disconnect,
      disconnectIfIdle,
      disconnectAll,
      sendPrompt,
      setMode,
      setConfigOption,
      cancel,
      goalControl,
      setActiveKey,
      releaseActiveKey,
      touchActivity,
      registerOpenTabKeys,
      registerLiveSurfaceKeys,
      bindTranscriptView,
      clearAcpLoadError,
      attachDelegationChild,
      detachDelegationChild,
      reapplyConfig,
      reconnect,
      getReconnectInfo,
      dismissConfigStale,
      dismissSessionFailuresAction,
      registerSessionFailureActions,
    ]
  )

  return (
    <AcpActionsContext.Provider value={actions}>
      <ConnectionStoreContext.Provider value={storeApi}>
        <AcpEventSubscriberContext.Provider value={eventSubscriberApi}>
          {children}
        </AcpEventSubscriberContext.Provider>
      </ConnectionStoreContext.Provider>
    </AcpActionsContext.Provider>
  )
}
