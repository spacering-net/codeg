"use client"

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import type { ComposerAgentPicker } from "@/components/chat/settings-agent-rail"
import { ConversationShell } from "@/components/chat/conversation-shell"
import type { ConversationFolderPickerOverride } from "@/components/chat/conversation-context-bar"
import type { ComposerInjectContent } from "@/components/chat/message-input"
import {
  useComposerReadiness,
  useComposerTrustNotice,
} from "@/components/chat/composer/composer-readiness"
import {
  trackPromptSend,
  UnsentPromptList,
  useUnsentPrompts,
  type TrackedPrompt,
} from "@/components/chat/composer/unsent-prompts"
import { useComposerSettings } from "@/components/chat/composer/use-composer-settings"
import { useContinueCutOff } from "@/components/chat/cut-off-turn"
import {
  connectionOnOtherSource,
  useComposerSource,
  useSourceRefusal,
} from "@/components/chat/source-menu"
import { useAgentSwitch } from "@/components/chat/source-menu/use-agent-switch"
import { useKnownCommands } from "@/components/chat/source-menu/use-known-commands"
import { useSourceNeeded } from "@/components/chat/source-needed"
import {
  ConversationStopCard,
  UnsettledMessageCard,
} from "@/components/chat/stop-card"
import { openTrustRequest } from "@/components/chat/trust-card"
import {
  MessageListView,
  type LiveRunsSource,
} from "@/components/message/message-list-view"
import {
  OwnConnectionProvider,
  type OwnConnection,
} from "@/components/message/own-connection-context"
import { useAcpActions } from "@/contexts/acp-connections-context"
import {
  useAgentAvailability,
  useAgentFallback,
} from "@/hooks/use-agent-availability"
import { useConnectionLifecycle } from "@/hooks/use-connection-lifecycle"
import { useConversationDetail } from "@/hooks/use-conversation-detail"
import {
  acpStopAsyncTask,
  createChatConversation,
  createConversation,
  createChatDir,
  openSettingsWindow,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import {
  deniedDraftBlocks,
  type PromptDeniedError,
} from "@/lib/extensions/acp-compat"
import { notify } from "@/lib/notify"
import { isConnectionReady } from "@/lib/queue-flush"
import { getAgentLabel } from "@/lib/custom-agents"
import {
  extractUserImagesFromDraft,
  getPromptDraftDisplayText,
  promptDraftTitleSeed,
} from "@/lib/prompt-draft"
import { getSavedModeId } from "@/lib/selector-prefs-storage"
import type {
  AgentType,
  ContentBlock,
  MessageTurn,
  PromptDraft,
  PromptInputBlock,
} from "@/lib/types"
import type {
  AgentInstanceId,
  AgentRequest,
  RequestAnswer,
} from "@/lib/agent-contract"
import {
  answerRequest,
  useOpenRequests,
} from "@/components/chat/connection-blocking-prompts"
import { cn, randomUUID } from "@/lib/utils"
import type { SentBefore } from "@/lib/waiting-prompts"
import { userPromptHistory } from "@/lib/composer-history"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { switchOfNextMessage } from "@/stores/conversation-source-store"
import { useConversationStop } from "@/stores/conversation-stops-store"
import {
  useConversationRuntimeActions,
  useConversationRuntimeStore,
  type OptimisticTurn,
} from "@/stores/conversation-runtime-store"
import { selectTimelineView } from "@/stores/conversation-runtime/selectors"
import { settleSourceRefusal } from "@/stores/source-refusals-store"
import {
  hasUnansweredPrompt,
  mayHaveBegunTurn,
} from "@/stores/unsent-prompts-store"
import { userTurnsOfTimeline } from "@/lib/adapters/timeline-turns"
import { useShallow } from "zustand/react/shallow"

/**
 * A live conversation rendered INSIDE a canvas card: transcript, composer,
 * streaming reply, permission / question / plan-approval prompts, and the
 * mode & config selectors.
 *
 * It is deliberately NOT `ConversationTabView` (conversation-detail-panel.tsx),
 * which is welded to the tab store — it resolves its folder from its own tab
 * row, binds drafts through `bindConversationTab`, and pins/closes tabs. A
 * canvas card has no tab. Instead this composes the SAME primitives that view
 * is built from, so the behaviour that matters is shared code rather than a
 * copy:
 *
 *   `useConnectionLifecycle`  connect / send / cancel / respond-permission
 *   `useConversationDetail`   the persisted transcript
 *   `bindTranscriptView`      the connection's transcript → the runtime store
 *   `MessageListView`         the transcript (reads turns by conversation id)
 *   `ConversationShell`       composer + the three interrupt dialogs
 *
 * What it deliberately leaves out: the message queue, live-feedback steering,
 * and transcript export. Those belong
 * to the full workspace surface, which the card's "open in workspace" menu
 * entry is one click away from. Without a queue, a message written while the
 * agent is still answering stays in the composer (`MessageInput` holds it), and
 * one that bounces off a turn the card hadn't heard of yet is handed back there.
 *
 * `contextKey` is the ACP connection key and must be STABLE for the card's
 * lifetime; when this conversation is also open in a workspace tab, the two
 * keys differ and the second one attaches to the first's connection as a
 * co-controlling viewer (see the discovery gate in `acp-connections-context`).
 */

// Matches the repo's other pre-paint effects (`agent-selector`,
// `use-reference-search`): the same hook, minus the warning under the static
// export's prerender, where there is no layout to read.
const useIsomorphicLayoutEffect =
  typeof window !== "undefined" ? useLayoutEffect : useEffect

const NOTHING = () => {}

/** Where an unsent draft card will create its conversation. */
export type CanvasDraftTarget =
  | { kind: "folder"; folderId: number; workingDir: string }
  | { kind: "chat" }

interface CanvasConversationSurfaceProps {
  contextKey: string
  /** A saved ask can be reopened under a different connection key. */
  draftStorageKey?: string
  /** Persisted conversation, or `null` for a draft that hasn't been sent yet. */
  conversationId: number | null
  agentType: AgentType
  /** Draft cards let the user switch agents before the first send. */
  onAgentTypeChange?: (agentType: AgentType) => void
  /** Draft cards only — where the conversation will be created. */
  draftTarget?: CanvasDraftTarget
  /**
   * Fired once the draft's first send created the row, so the canvas can
   * persist the card as a real `kind=conversation` node and drop the draft.
   */
  onConversationCreated?: (conversationId: number, folderId: number) => void
  /**
   * Replaces how a `kind: "folder"` draft creates its row on the first send
   * (`createConversation` otherwise) — the ask panel creates an ask
   * conversation linked to its main one. `agentInstance` is what the draft
   * was set to by hand; without it the rules pick. Resolves to the new row
   * and the folder it landed in.
   */
  createDraftConversation?: (
    agentType: AgentType,
    title: string | undefined,
    agentInstance?: AgentInstanceId
  ) => Promise<{ conversationId: number; folderId: number }>
  /**
   * A message to send on its own as soon as the connection is ready — the
   * first message of an ask written before this surface existed. Sent once;
   * `onInitialSendConsumed` fires when it has been handed over (sent, or put
   * back into the composer because the connection failed). MUST stay the same
   * object until then.
   */
  initialSend?: { draft: PromptDraft; modeId: string | null } | null
  onInitialSendConsumed?: () => void
  /**
   * True while a send is on its way: the first one, from minting the
   * conversation row, or a later one until the agent has it. The draft card
   * hides its discard button for that window — the row and the prompt are
   * already in flight and cannot be recalled — and the ask panel keeps the
   * surface, whose connection would end with it.
   */
  onCreatingChange?: (creating: boolean) => void
  /** Keep a text selection from this card's transcript as a note on the board.
   *  Omitted where the caller has no geometry to place one (draft cards), and
   *  the bubble then simply doesn't offer it. MUST be referentially stable. */
  onSaveSelectionAsNote?: (text: string) => void
  /**
   * Identity + switching for the folder chip under the composer. A canvas card
   * has no tab, and without this the chip resolves the workspace's ACTIVE tab
   * instead — every card showed that tab's folder and switching moved that tab.
   */
  folderPickerOverride?: ConversationFolderPickerOverride
  /** The surface is the ask panel's: a check's "how it was checked" opens
   *  in that panel too (`MessageListView.checksOpenInPanel`). A canvas card
   *  has no panel beside it and opens a tab. */
  checksOpenInPanel?: boolean
  /** Finish a queued first send while hidden, without claiming activeKey. */
  connectInBackground?: boolean
  /** See `MessageListView.takesJumps`. */
  takesJumps?: boolean
  /** Focus/priority hint for the connection lifecycle and the transcript. */
  isActive?: boolean
  className?: string
}

/**
 * Stable negative runtime key for a draft (mirrors `ConversationTabView`'s
 * `buildVirtualConversationId`): the runtime session must exist before the row
 * does, and it must not move when the row arrives.
 *
 * Seeded on the CONTEXT KEY rather than on the draft's own id because the two
 * cards involved in a first send are not the same card. The draft's transcript
 * — the optimistic user turn, the reply in flight, `awaiting_persist` — lives
 * under this id, and the pinned card that replaces it mounts on the real
 * conversation id. That card INHERITS the draft's context key (see
 * `materializeDraft`), so this function is how the hand-off names the session
 * it has to carry over. Exported for exactly that one caller.
 */
export function draftRuntimeConversationId(contextKey: string): number {
  let hash = 0
  for (let i = 0; i < contextKey.length; i += 1) {
    hash = (hash * 31 + contextKey.charCodeAt(i)) | 0
  }
  return -(Math.abs(hash) + 1)
}

function buildOptimisticUserTurn(draft: PromptDraft, fallback: string) {
  const text = getPromptDraftDisplayText(draft, fallback)
  const blocks: ContentBlock[] = []
  for (const image of extractUserImagesFromDraft(draft)) {
    blocks.push({
      type: "image",
      data: image.data,
      mime_type: image.mime_type,
      uri: image.uri ?? null,
    })
  }
  blocks.push({ type: "text", text })
  return {
    id: `optimistic-${randomUUID()}`,
    role: "user",
    blocks,
    timestamp: new Date().toISOString(),
  } satisfies MessageTurn
}

export function CanvasConversationSurface({
  contextKey,
  draftStorageKey = `canvas-draft:${contextKey}`,
  conversationId,
  agentType,
  onAgentTypeChange,
  draftTarget,
  onConversationCreated,
  createDraftConversation,
  initialSend,
  onInitialSendConsumed,
  onCreatingChange,
  onSaveSelectionAsNote,
  folderPickerOverride,
  checksOpenInPanel = false,
  takesJumps = false,
  isActive = true,
  connectInBackground = false,
  className,
}: CanvasConversationSurfaceProps) {
  const t = useTranslations("Canvas")
  const sharedT = useTranslations("Folder.chat.shared")
  const tAsyncTasks = useTranslations("Folder.chat.asyncTasks")
  const tComposer = useTranslations("Folder.chat.messageInput")
  const tExt = useTranslations("extensions.X3")
  const acpActions = useAcpActions()
  const {
    appendOptimisticTurn,
    removeOptimisticTurn,
    migrateConversation,
    refetchDetail,
    setDbConversationId,
    setExternalId,
    setSyncState,
  } = useConversationRuntimeActions()
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )
  const upsertFolder = useAppWorkspaceStore((s) => s.upsertFolder)

  // Fixed at mount, like the tab view's: a draft streams under a virtual id and
  // must keep it after the real row lands, or the live turn loses its session.
  const [effectiveConversationId] = useState(
    () => conversationId ?? draftRuntimeConversationId(contextKey)
  )
  // Whether this card is RE-ENTERING a runtime session some earlier surface
  // already loaded, rather than opening one cold — see the repair effect below.
  // Read at mount, before the hand-off effect can create one, so a card
  // arriving from a draft (whose session is still filed under the draft's
  // virtual id) correctly reads false and is left alone.
  const [reEnteringSession] = useState(
    () =>
      conversationId != null &&
      useConversationRuntimeStore
        .getState()
        .byConversationId.get(conversationId)?.detail != null
  )
  const [createdConversationId, setCreatedConversationId] = useState<
    number | null
  >(null)
  const dbConversationId = conversationId ?? createdConversationId
  const dbConversationIdRef = useRef(dbConversationId)
  useEffect(() => {
    dbConversationIdRef.current = dbConversationId
  }, [dbConversationId])

  /**
   * Adopt the session a draft was streaming into, if this card is the one that
   * replaced it.
   *
   * A pinned card minted by a first send INHERITS the draft's connection key
   * (see `materializeDraft`), and the draft ran under the runtime id that key
   * derives — there was no row yet when the user hit send, so the message they
   * sent, the reply already answering it, and the `awaiting_persist` that keeps
   * the next detail fetch from overwriting either, are all still filed under
   * it. Without this the card mounts on an empty session: the transcript says
   * there are no messages yet, and since the live sink follows the connection
   * key, the agent's answer arrives on its own with the user's message missing.
   *
   * It belongs HERE, in the arriving card, and not in the swap that creates it.
   * ReactFlow applies a changed `nodes` prop from a PASSIVE effect
   * (`StoreUpdater`), so the draft card outlives the render that drops it from
   * the board's node list — and a browser paint can fall in that gap. Moving
   * the session out any earlier empties it under a card that is still on
   * screen, which paints exactly the "no messages yet" this repairs.
   *
   * A layout effect lands it before this card's own first paint. Cards that
   * never were drafts name a session that was never created, and the reducer
   * ignores those; running twice is likewise a no-op, since the second call
   * finds nothing to move.
   */
  useIsomorphicLayoutEffect(() => {
    if (conversationId == null) return
    migrateConversation(
      draftRuntimeConversationId(contextKey),
      effectiveConversationId
    )
  }, [contextKey, conversationId, effectiveConversationId, migrateConversation])

  // Drafts only (codeg#1179): a persisted conversation keeps no local mode
  // pick — its composer reads the connection's recorded pick, else the mode
  // the backend restored from the conversation's own stored selection.
  const [modeId, setModeId] = useState<string | null>(() =>
    conversationId != null ? null : getSavedModeId(agentType)
  )
  // A draft card switching agents re-seeds from the new agent's default, as
  // the tab view does: a mode id both agents share must not carry over.
  const seededAgentRef = useRef(agentType)
  useEffect(() => {
    if (seededAgentRef.current === agentType) return
    seededAgentRef.current = agentType
    if (conversationId != null) return
    // eslint-disable-next-line react-hooks/set-state-in-effect -- re-seeds the draft's mode when its agent changes
    setModeId(getSavedModeId(agentType))
  }, [agentType, conversationId])
  // Sends handed back to the composer, which cleared itself as each went out
  // (see the bounce handler in `handleSend`). Oldest first, offered one at a
  // time: a second can bounce before the composer has taken the first.
  const [composerHandBacks, setComposerHandBacks] = useState<
    ComposerInjectContent[]
  >([])
  const handleComposerHandBackConsumed = useCallback(
    () => setComposerHandBacks((pending) => pending.slice(1)),
    []
  )
  const putUnsentBack = useCallback(
    (blocks: PromptInputBlock[]) =>
      setComposerHandBacks((pending) => [...pending, { handBack: blocks }]),
    []
  )
  const mountedRef = useRef(true)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])
  // Whether a message that did not go out can wait in this composer. Off
  // screen (an ask another one took the place of) it may be gone before it
  // has the text: the conversation's "not sent" list takes it then.
  const composerShownRef = useRef(isActive)
  useEffect(() => {
    composerShownRef.current = isActive
    return () => {
      composerShownRef.current = false
    }
  }, [isActive])
  const [sendSignal, setSendSignal] = useState(0)
  const creatingRef = useRef(false)
  // Counted: a second send can overlap the first's answer.
  const sendsRef = useRef(0)
  const reportSend = useCallback(
    (begins: boolean) => {
      sendsRef.current += begins ? 1 : -1
      onCreatingChange?.(sendsRef.current > 0)
    },
    [onCreatingChange]
  )
  // Lock the source picker while the first send creates the conversation.
  // Tell the panel synchronously, before it consumes the queued message.
  const [creating, setCreating] = useState(false)
  const updateCreating = useCallback(
    (value: boolean) => {
      creatingRef.current = value
      setCreating(value)
      reportSend(value)
    },
    [reportSend]
  )
  // Draft cards mint their chat scratch dir once, so the ACP cwd never moves
  // between the eager connect and the first send.
  const chatDirRef = useRef<string | null>(null)
  const [chatDir, setChatDir] = useState<string | null>(null)

  const {
    detail,
    loading: detailLoading,
    error: detailError,
    acpLoadError,
  } = useConversationDetail(effectiveConversationId)

  const { externalId: runtimeExternalId } = useConversationRuntimeStore(
    useShallow((s) => ({
      externalId: s.byConversationId.get(effectiveConversationId)?.externalId,
    }))
  )
  const externalId =
    detail?.summary.external_id ?? runtimeExternalId ?? undefined

  // A persisted conversation must not connect before its stored session id has
  // arrived. `sessionId: undefined` makes the backend take `session/new`, and
  // the next prompt overwrites `external_id` with that fresh session — the
  // history the card is displaying is orphaned to an agent nobody can reach
  // again. The tab view gates on the same condition; a canvas card needs it
  // MORE, because a dormant card's detail fetch is still in flight at the
  // moment the user's first touch flips it live. cline can't resume a session
  // at all, so it never waits. A failed fetch waits forever rather than
  // guessing: the error is already on screen with a retry.
  const awaitingHistoricalSessionId =
    dbConversationId != null &&
    agentType !== "cline" &&
    (detailLoading || detailError != null || acpLoadError != null) &&
    externalId == null

  const summary = useAppWorkspaceStore((s) =>
    dbConversationId != null
      ? (s.conversations.find((c) => c.id === dbConversationId) ?? null)
      : null
  )
  // A row the workspace list doesn't carry (an ask conversation) still knows
  // its folder through `draftTarget`.
  const boundFolderId =
    summary?.folder_id ??
    (draftTarget?.kind === "folder" ? draftTarget.folderId : null)
  const folderPath = useAppWorkspaceStore((s) => {
    const id =
      boundFolderId ??
      (draftTarget?.kind === "folder" ? draftTarget.folderId : null)
    return id != null
      ? (s.allFolders.find((f) => f.id === id)?.path ?? null)
      : null
  })

  const workingDir =
    folderPath ??
    (draftTarget?.kind === "folder" && draftTarget.workingDir
      ? draftTarget.workingDir
      : null) ??
    chatDir ??
    undefined

  // A folderless draft needs its scratch dir before the connection can be
  // established at all — mint it once, eagerly. Gated on `isActive` because a
  // draft card restored from a previous visit is dormant: minting there would
  // leave a fresh scratch directory on disk on every single canvas visit, for a
  // card the user may never touch again.
  useEffect(() => {
    if (!isActive && !connectInBackground) return
    if (draftTarget?.kind !== "chat") return
    if (chatDirRef.current != null) return
    let cancelled = false
    void (async () => {
      try {
        const dir = await createChatDir()
        if (cancelled) return
        chatDirRef.current = dir.path
        setChatDir(dir.path)
      } catch (e) {
        console.error("[canvas] prepare chat dir:", e)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [draftTarget?.kind, isActive, connectInBackground])

  // Which agent the next message goes to, and picking another one for it; a
  // draft's is the one its card names.
  const agentSwitch = useAgentSwitch({
    conversationId: dbConversationId,
    rowAgent: agentType,
    loadedRow: detail?.summary,
    folderId: boundFolderId,
  })
  const {
    composerAgent,
    sessionAgent,
    openSettings: askForMode,
    trackSend: trackSwitch,
  } = agentSwitch
  // What it runs on: a draft's pick, or by the rules; else what the row names.
  const composerSource = useComposerSource({
    contextKey,
    agentType: composerAgent,
    nextAgent: agentSwitch.nextAgent,
    folderId: boundFolderId,
    conversationId: dbConversationId,
    loadedRow: detail?.summary,
    runtimeConversationId: effectiveConversationId,
    locked: creating,
  })
  const { agentInstance, held: sourceHeld, sessionHeld } = composerSource
  const tellSourceRefusal = useSourceRefusal()
  const {
    notInstalled: selectedAgentNotInstalled,
    noneEnabled: noAgentEnabled,
    blockedMessage: agentBlockedMessage,
  } = useAgentAvailability(composerAgent)

  // The conversation's open requests, and the one among them that comes before
  // the agent's session: whether it may open the folder.
  const openRequests = useOpenRequests(effectiveConversationId)
  const openTrust = openTrustRequest(openRequests)

  const canConnect =
    workingDir != null &&
    !awaitingHistoricalSessionId &&
    !sessionHeld &&
    !(selectedAgentNotInstalled && dbConversationId == null)
  const {
    conn,
    selectorsPending,
    selectorsLoading: sessionSettingUp,
    autoConnectError,
    handleFocus,
    handleSend: lifecycleSend,
    handleSetConfigOption,
    handleCancel,
    admitting,
  } = useConnectionLifecycle({
    contextKey,
    agentType: sessionAgent,
    agentInstance,
    // Without a cwd there is nothing to connect to yet (a chat draft before its
    // scratch dir lands); auto-connect would fire with an undefined dir. Nor
    // without a source it can use, which no other one stands in for, nor for a
    // draft whose agent isn't installed: its settings say so instead.
    isActive: isActive && canConnect,
    // The historical-session wait is a WAIT, not idleness — surface it so the
    // card's composer shows selector placeholders instead of a bare row (the
    // cwd wait has nothing to report: a dormant draft card isn't opening).
    autoConnect: (isActive || connectInBackground) && canConnect,
    preparing: isActive && awaitingHistoricalSessionId,
    asksTrust: openTrust !== null,
    workingDir,
    sessionId:
      dbConversationId != null && agentType !== "cline"
        ? externalId
        : undefined,
    // Cross-surface viewer attach: when this conversation is already live on
    // another surface (a workspace tab, another window), join that connection
    // instead of spawning a second agent for the same session.
    conversationId: dbConversationId ?? undefined,
  })
  const connStatus = conn.status
  // The agent picked for the next message while the one before is still
  // connected: none any more once the connection is the new one's.
  const picked = agentSwitch.pending?.agent ?? null
  const nextAgent = picked === conn.agentType ? null : picked
  // The one before needn't be there for a message to it.
  const connectForMessage = nextAgent === null ? handleFocus : NOTHING
  // Stopped because what it ran on can't be used. The turn is held open, but
  // nothing runs in it: a message goes out at once, unless the conversation
  // is being taken further already.
  const stopPhase = useConversationStop(dbConversationId)?.phase ?? null
  const stopped = stopPhase !== null
  const stopHolds = stopped && stopPhase !== "taken"
  const turnRuns = connStatus === "prompting" && !stopHolds
  // Nor does a message to another agent wait for the one before.
  const sendStatus =
    turnRuns || (nextAgent === null && connStatus !== "prompting")
      ? connStatus
      : "connected"
  const connSessionId = conn.sessionId

  // A draft card can switch agents, and `connect()` tears the previous agent's
  // connection down only once the new pick starts to connect. Until then — and
  // for good when the pick can't connect at all — the connection under
  // this key still belongs to the agent the user just left, often already
  // `connected`. Never present it as the selected agent's: its mode and config
  // chips are not this agent's, and a send would reach the agent the user left
  // while the conversation row is filed under the one they picked. Same rule as
  // the tab view's `connIsForOtherAgent` (conversation-detail-panel.tsx).
  // A draft whose source was switched is in the same place until the switch
  // completes, and one with nothing to run on until that changes, though a turn
  // that still runs ends as it would. Another agent picked for a conversation's
  // next message is no such switch: the conversation is still with the one
  // before.
  const connIsForOtherAgent =
    (nextAgent === null &&
      conn.agentType != null &&
      conn.agentType !== composerAgent) ||
    (sourceHeld && connStatus !== "prompting") ||
    (dbConversationId == null && connectionOnOtherSource(conn, agentInstance))
  // An agent that is answering here can run, whatever is said of it since.
  const agentAnswering =
    !connIsForOtherAgent &&
    nextAgent === null &&
    (connStatus === "connected" || connStatus === "prompting")
  // With nothing to run it on, whether the agent itself is there.
  const agentAlone =
    composerSource.preview?.type === "no_source" ? composerAgent : null
  // Why what it runs on can't start, told and fixed over the composer.
  const {
    notice: readinessNotice,
    dialogs: readinessDialogs,
    blocked: sourceBlocked,
    agentMissing,
    signInForModels,
  } = useComposerReadiness({
    instance:
      noAgentEnabled && dbConversationId == null
        ? null
        : (composerSource.source ?? agentAlone),
    agentType: composerAgent,
    enabled: isActive,
    answering: agentAnswering,
    welcome: false,
    onReady: connectForMessage,
  })
  const trustNotice = useComposerTrustNotice({
    contextKey,
    agentType: sessionAgent,
    // Asked again only of the agent the next message goes to.
    answering: agentAnswering || nextAgent !== null,
    error: conn.error,
    errorCode: conn.errorCode,
    connectError: autoConnectError,
  })
  // What the composer shows. Only ever differs from `connStatus` while the
  // connection belongs to another agent: still `connecting` while the switch
  // can complete, `disconnected` when the selected agent can't connect at all,
  // or the one picked for the next message can't start.
  const nextAgentBlocked = nextAgent !== null && sourceBlocked && !turnRuns
  const composerStatus = connIsForOtherAgent
    ? selectedAgentNotInstalled || sourceBlocked || sourceHeld
      ? "disconnected"
      : "connecting"
    : nextAgentBlocked
      ? "disconnected"
      : sendStatus
  const connectionCommands = connIsForOtherAgent ? null : conn.availableCommands
  // The composer's are those of the agent it is for.
  const knownCommands = useKnownCommands(nextAgent, workingDir)
  const composerCommands =
    nextAgent === null ? connectionCommands : knownCommands

  /**
   * Re-entry repair: let the database have the last word on a session this
   * card is coming back to.
   *
   * The canvas is a full-page route, so leaving it for the tasks or token page
   * UNMOUNTS every card, while the workspace's own tabs are merely hidden. A
   * card therefore has to survive its conversation moving on without it, and
   * the runtime session it leaves behind does not:
   *
   *   - the transcript view is bound by THIS component, so while the card is
   *     gone nothing shows the connection's transcript in this session, and
   *     what it held goes stale as the agent keeps working;
   *   - `awaiting_persist`, pinned by the send, is cleared only by a completion
   *     this client observed — a turn that ends unwatched, or dies with its
   *     connection and emits no completion at all, leaves it pinned with the
   *     optimistic user turn duplicated underneath;
   *   - and `useConversationDetail` never re-fetches a detail it already holds,
   *     so none of it heals. Collapsing and re-expanding the card, or coming
   *     back tomorrow, shows the same truncated transcript until the app
   *     restarts.
   *
   * Unpinning `awaiting_persist` first drops the optimistic echo a send left
   * pinned, and the refetch reads the transcript again. It is gated on this
   * card's own connection not being the one prompting, because then the send
   * really is still in flight. A turn running anywhere ELSE is protected by
   * the transcript itself: a reload of a live connection's snapshot carries
   * the running turn as it stands.
   *
   * The one state neither guard covers is a prompt that has left `handleSend`
   * but not yet reached the backend: `sendPrompt` does not set `prompting`
   * optimistically, and the detail cannot be marked in-flight for a turn nobody
   * has been told about. Re-entering THERE would clear the optimistic echo of a
   * message that is on its way. Reaching it means leaving the canvas and coming
   * back inside a single `acp_prompt` round trip — two deliberate navigations,
   * milliseconds apart — and the message itself is not lost either way, since
   * the backend goes on to persist it and the next fetch shows it. Closing it
   * would take a send timestamp the runtime store does not keep; it is left
   * open knowingly rather than by omission.
   *
   * Latching after ONE pass — even a pass that found the card's own connection
   * prompting and so left the pin alone — is likewise deliberate. This is the
   * fallback for turns that ended while the card was ABSENT; a turn that ends
   * while it is MOUNTED is settled by the prompting → idle edge below, which
   * fires for a connection that was removed as readily as one that finished
   * (`useConnection` reports a missing entry as `status: null`). Retrying here
   * would only race that.
   */
  const repairedRef = useRef(false)
  useEffect(() => {
    if (!reEnteringSession || repairedRef.current) return
    repairedRef.current = true
    const session = useConversationRuntimeStore
      .getState()
      .byConversationId.get(effectiveConversationId)
    if (
      session?.syncState === "awaiting_persist" &&
      connStatus !== "prompting"
    ) {
      setSyncState(effectiveConversationId, "idle")
    }
    refetchDetail(effectiveConversationId)
  }, [
    connStatus,
    effectiveConversationId,
    reEnteringSession,
    refetchDetail,
    setSyncState,
  ])

  // The connection's transcript → this card's runtime session: its snapshot
  // loads here and its `agent://event`s apply on top. Bound per contextKey, so
  // a workspace tab showing the same conversation keeps its own binding.
  useEffect(
    () => acpActions.bindTranscriptView(contextKey, effectiveConversationId),
    [acpActions, contextKey, effectiveConversationId]
  )

  // Mirror the resolved session id into the runtime store so a reconnect
  // resumes the same agent session instead of falling back to session/new.
  useEffect(() => {
    if (!connSessionId) return
    setExternalId(effectiveConversationId, connSessionId)
  }, [connSessionId, effectiveConversationId, setExternalId])

  // Whether a pick here is still a DRAFT's — the only picks that write the
  // new-conversation default (codeg#1179): no row yet and none being created.
  const isDraftForDefaults = useCallback(
    () => dbConversationIdRef.current == null && !creatingRef.current,
    []
  )
  const {
    modes: sessionModes,
    configOptions: connectionConfigOptions,
    modelsNeedSignIn,
    selectedModeId,
    promptCapabilities,
    onAttachmentsHeld,
    loading: settingsLoading,
    holding: settingsHeld,
    changeOption: handleConfigOptionChange,
    changeMode: handleModeChange,
  } = useComposerSettings({
    contextKey,
    agentType: composerAgent,
    composerSource,
    conversationId: dbConversationId,
    folder: boundFolderId === null ? null : (workingDir ?? null),
    workingDir,
    runtimeConversationId: effectiveConversationId,
    conn,
    turnRuns,
    connIsForOtherAgent: connIsForOtherAgent || nextAgent !== null,
    usable:
      agentBlockedMessage === null &&
      !sourceBlocked &&
      signInForModels === undefined,
    starting: selectorsPending || composerStatus === "connecting",
    modeId,
    setModeId,
    isDraftForDefaults,
    setConfigOption: handleSetConfigOption,
  })
  const connectionModes = useMemo(
    () => sessionModes?.available_modes ?? [],
    [sessionModes]
  )
  // A session that is still being set up takes no message yet, nor does a
  // draft while the row its first message goes to is being created.
  const selectorsLoading =
    (sessionSettingUp && nextAgent === null) ||
    settingsHeld ||
    (creating && dbConversationId == null)
  // For the first send's draft → persisted hand-over (read inside an async
  // continuation).
  const draftModeIdRef = useRef(modeId)
  const appliedModeIdRef = useRef(sessionModes?.current_mode_id ?? null)
  const connRef = useRef(conn)
  useEffect(() => {
    draftModeIdRef.current = modeId
    appliedModeIdRef.current = sessionModes?.current_mode_id ?? null
    connRef.current = conn
  })
  const handleSendRef =
    useRef<
      (
        draft: PromptDraft,
        modeId?: string | null,
        opts?: { sent?: SentBefore }
      ) => unknown
    >(NOTHING)

  // Why a message stays in the composer.
  const tellHeld = useCallback(
    () =>
      notify({
        level: "info",
        key: `held-while-responding:${contextKey}`,
        title: tComposer("heldWhileResponding"),
      }),
    [contextKey, tComposer]
  )

  const handleSend = useCallback(
    (
      draft: PromptDraft,
      selectedModeIdArg?: string | null,
      opts?: {
        /** The message continues a turn that Codeg's closing cut off: it goes
         *  out only if nobody has continued it yet. */
        continuesCutOff?: boolean
        /** It went out before: under the same id it goes out once at most. */
        sent?: SentBefore
      }
    ) => {
      // Bail BEFORE the optimistic turn exists. A second submit while the first
      // one is still minting the conversation row cannot be sent (there is no
      // row to send it against yet), and painting it into the transcript first
      // would leave the user looking at a message that was never delivered and
      // never rolled back.
      // `false`: not taken, so the composer keeps it.
      const alreadyPersisted = dbConversationIdRef.current != null
      if (!alreadyPersisted && (creatingRef.current || !draftTarget)) {
        return false
      }
      // The composer already reads as not ready while the connection belongs
      // to another agent; this catches a submit that races the switch.
      if (connIsForOtherAgent) return false
      // Nothing goes past a message that is out without an answer yet.
      const boundId = dbConversationIdRef.current
      if (boundId != null && hasUnansweredPrompt(boundId)) {
        tellHeld()
        return false
      }

      const builtTurn = buildOptimisticUserTurn(
        draft,
        sharedT("attachedResources")
      )
      const optimisticTurn: OptimisticTurn = opts?.sent
        ? { ...builtTurn, id: opts.sent.opId }
        : builtTurn
      // One that goes on with a turn stays with the agent it was for.
      if (boundId != null && !opts?.continuesCutOff) {
        optimisticTurn.coming = switchOfNextMessage(boundId)
      }
      appendOptimisticTurn(
        effectiveConversationId,
        optimisticTurn,
        optimisticTurn.id
      )
      setSendSignal((prev) => prev + 1)
      setSyncState(effectiveConversationId, "awaiting_persist")
      // Rolled back against BOTH ids the turn can be filed under. A rejection
      // is a round trip of its own, so it can land after the row has arrived
      // and the card that replaced this one has adopted the session onto the
      // row id (see the hand-off above). Naming only the id this component
      // mounted with would then no-op on a session that no longer exists and
      // strand the failed message on the card that took over — dimmed, under a
      // typing indicator, with `awaiting_persist` pinned so no refetch clears
      // it either. Both calls ignore a turn that isn't there, so this is
      // unconditional rather than a guess about which one won.
      const onSendFailed = () => {
        removeOptimisticTurn(effectiveConversationId, optimisticTurn.id)
        const persistedId = dbConversationIdRef.current
        if (persistedId != null && persistedId !== effectiveConversationId) {
          removeOptimisticTurn(persistedId, optimisticTurn.id)
        }
      }
      // One that failed for good goes on the composer's "not sent" list,
      // which says why (no toast then), and so does one the agent turns out
      // never to have got.
      let tracked: TrackedPrompt | null = null
      const sendOutcome = (rowId: number) => {
        const sending = trackPromptSend(
          { owner: rowId, runtimeConversationId: effectiveConversationId },
          {
            opId: optimisticTurn.id,
            draft,
            modeId: selectedModeIdArg ?? null,
            sentAt: opts?.sent?.sentAt,
            unstored: opts?.continuesCutOff,
          }
        )
        tracked = sending
        const onSwitchRefused = trackSwitch()
        return {
          showsSendFailure: true,
          onDispatch: () => {
            settleSourceRefusal(rowId)
            sending.onDispatch()
          },
          watch: sending.watch,
          onAdmitted: sending.admitted,
          // Its connection was gone: certainly not sent. There is no queue
          // here to wait in for the next one, so it is listed.
          onNotSent: () => {
            onSendFailed()
            // Offered again where it was.
            if (opts?.continuesCutOff) sending.settled()
            else sending.failed(null)
          },
          onSendFailed: (error: unknown) => {
            onSendFailed()
            const giveUp = () => sending.failed(error)
            // Once the answer that lets it go is rendered.
            const again = () =>
              setTimeout(() => {
                const sent = sending.before()
                sending.settled()
                const taken =
                  mountedRef.current &&
                  handleSendRef.current(draft, undefined, { sent })
                if (taken === false) giveUp()
              })
            if (onSwitchRefused(error, { again, giveUp })) return
            // Refused for what it runs on: the message waits in the composer
            // until that is settled. The card of the new conversation may
            // have taken this one's place meanwhile: then on its list.
            if (tellSourceRefusal(error, rowId) && composerShownRef.current) {
              sending.settled()
              putUnsentBack(draft.blocks)
            } else {
              giveUp()
            }
          },
        }
      }
      // No message queue on this surface, so a send the backend bounces (a
      // turn already in flight) has nowhere to wait. The composer holds one
      // written while the card can SEE the agent answering; what lands here is
      // a turn it hadn't heard of yet — started from another surface, or its
      // `prompting` still on the way. Rolling the message back used to be all
      // that happened, and the composer had cleared itself when it went out, so
      // it was simply gone, with no notice either. Hand it back instead.
      const onTurnInProgress = () => {
        onSendFailed()
        if (!composerShownRef.current && !opts?.continuesCutOff) {
          tracked?.failed(null)
          return
        }
        tracked?.settled()
        // The turn it met has continued the conversation already.
        if (opts?.continuesCutOff) return
        setComposerHandBacks((pending) => [
          ...pending,
          { handBack: draft.blocks },
        ])
        tellHeld()
      }
      // Refused by an extension, or stopped while the extensions admitted it
      // (plan §7.3): nothing went out, so the draft goes back into the
      // composer; only a refusal is told about.
      const onPromptDenied = (error: PromptDeniedError) => {
        onSendFailed()
        if (!composerShownRef.current) {
          tracked?.failed(error)
          return
        }
        tracked?.settled()
        setComposerHandBacks((pending) => [
          ...pending,
          { handBack: deniedDraftBlocks(error, draft.blocks) },
        ])
        if (!error.cancelled) {
          notify({
            level: "warning",
            key: `prompt-denied:${contextKey}`,
            title: tExt("denied"),
            description: error.reason,
          })
        }
      }

      // Somebody else continued the cut-off turn first: this message was not
      // sent, and the conversation is read again to show what went out.
      const onAlreadyContinued = () => {
        onSendFailed()
        tracked?.settled()
        refreshConversations()
        refetchDetail(effectiveConversationId)
      }

      const persistedId = dbConversationIdRef.current
      if (persistedId) {
        reportSend(true)
        void (async () => {
          try {
            await lifecycleSend(draft, selectedModeIdArg, {
              folderId: boundFolderId ?? undefined,
              conversationId: persistedId,
              clientMessageId: optimisticTurn.id,
              continuesCutOff: opts?.continuesCutOff,
              onAlreadyContinued,
              onTurnInProgress,
              onPromptDenied,
              ...sendOutcome(persistedId),
            })
          } finally {
            reportSend(false)
          }
        })()
        return
      }

      // Draft: create the row BEFORE the prompt goes out, so the backend adopts
      // it instead of minting a duplicate (same ordering as the tab view). The
      // guard for this branch already ran above, before the optimistic turn.
      if (!draftTarget) return
      updateCreating(true)
      // Lock the selectors for the whole first-send attempt (codeg#1179); one
      // `finally` releases it on every exit. Keyed by contextKey, so it
      // survives the card being replaced once the row exists.
      const firstSendLock = connRef.current.beginFirstSend()
      let handOver: Promise<unknown> | null = null
      void (async () => {
        try {
          const title = promptDraftTitleSeed(
            draft,
            sharedT("attachedResources")
          )
          let newId: number
          let sendFolderId: number
          if (draftTarget.kind === "chat") {
            const res = await createChatConversation(
              agentType,
              title || undefined,
              chatDirRef.current ?? undefined,
              agentInstance
            )
            newId = res.conversationId
            sendFolderId = res.folderId
            // Seed the hidden chat folder so the card's cwd resolves on the
            // next render without waiting for a workspace refresh.
            upsertFolder(res.folder)
          } else if (createDraftConversation) {
            const created = await createDraftConversation(
              agentType,
              title || undefined,
              agentInstance
            )
            newId = created.conversationId
            sendFolderId = created.folderId
          } else {
            newId = await createConversation(
              draftTarget.folderId,
              agentType,
              title || undefined,
              agentInstance
            )
            sendFolderId = draftTarget.folderId
          }
          dbConversationIdRef.current = newId
          // Draft → persisted: hand the draft's mode pick to the connection's
          // composer record in the same step that publishes the row id.
          {
            const pick = draftModeIdRef.current
            if (!pick || pick === appliedModeIdRef.current) {
              // Nothing pending: follow the connection from here.
              setModeId(null)
            } else {
              handOver = connRef.current
                .setComposerMode(pick, { initial: true })
                // Recorded or vetoed: the connection's record rules now; an
                // older server keeps the local pick (the send applies it).
                .then(() => setModeId(null))
                .catch((e: unknown) =>
                  console.error("[canvas] composer hand-over:", e)
                )
            }
          }
          setExternalId(effectiveConversationId, connSessionId ?? null)
          setDbConversationId(effectiveConversationId, newId)
          setCreatedConversationId(newId)
          refreshConversations()
          onConversationCreated?.(newId, sendFolderId)
          await lifecycleSend(draft, selectedModeIdArg, {
            folderId: sendFolderId,
            conversationId: newId,
            clientMessageId: optimisticTurn.id,
            onTurnInProgress,
            onPromptDenied,
            ...sendOutcome(newId),
          })
        } catch (e) {
          console.error("[canvas] create conversation:", e)
          // Restore the pre-send state whole: no ghost turn stuck in
          // awaiting_persist, and the error visible rather than silent — as
          // a notification, like every verdict on a click.
          removeOptimisticTurn(effectiveConversationId, optimisticTurn.id)
          setSyncState(effectiveConversationId, "idle")
          // The composer cleared itself when the message went out; nothing was
          // delivered, so hand it back rather than lose what the user wrote.
          setComposerHandBacks((pending) => [
            ...pending,
            { handBack: draft.blocks },
          ])
          notify({
            level: "error",
            key: `canvas-create-failed:${contextKey}`,
            title: t("createFailed"),
            description: toErrorMessage(e),
          })
        } finally {
          if (handOver) await handOver
          connRef.current.releaseFirstSend(firstSendLock)
          updateCreating(false)
        }
      })()
    },
    [
      agentInstance,
      agentType,
      appendOptimisticTurn,
      boundFolderId,
      connIsForOtherAgent,
      connSessionId,
      contextKey,
      createDraftConversation,
      updateCreating,
      draftTarget,
      effectiveConversationId,
      lifecycleSend,
      onConversationCreated,
      trackSwitch,
      putUnsentBack,
      refetchDetail,
      refreshConversations,
      removeOptimisticTurn,
      reportSend,
      setDbConversationId,
      setExternalId,
      setSyncState,
      sharedT,
      t,
      tExt,
      tellHeld,
      tellSourceRefusal,
      upsertFolder,
    ]
  )
  useEffect(() => {
    handleSendRef.current = handleSend
  }, [handleSend])

  // The card's open requests, each answered with `respondToRequest` on its
  // connection; a card goes when its request is resolved or withdrawn.
  const requestConnectionId = conn.connectionId
  const handleRespondRequest = useCallback(
    (request: AgentRequest, answer: RequestAnswer) =>
      answerRequest(requestConnectionId, request, answer),
    [requestConnectionId]
  )

  // Client-local, like the conversation panel's — and what lets the muted
  // "recovered" line expire on its own.
  const handleSessionFailureDismiss = useCallback(
    (ids: string[]) => acpActions.dismissSessionFailures(contextKey, ids),
    [acpActions, contextKey]
  )

  /** Stop one AIR async task. `false` (the adapter declined) is surfaced —
   *  a successful stop announces itself by the row leaving the list, so
   *  silence would be indistinguishable from a click that did nothing. */
  const handleStopAsyncTask = useCallback(
    async (taskId: string) => {
      const connectionId = conn.connectionId
      if (!connectionId) return false
      try {
        const stopped = await acpStopAsyncTask(connectionId, taskId)
        if (!stopped) {
          notify({
            level: "warning",
            key: `async-task-stop:${connectionId}:${taskId}`,
            title: tAsyncTasks("stopDeclined"),
          })
        }
        return stopped
      } catch (err) {
        notify({
          level: "error",
          key: `async-task-stop:${connectionId}:${taskId}`,
          title: tAsyncTasks("stopFailed", { error: toErrorMessage(err) }),
        })
        return false
      }
    },
    [conn.connectionId, tAsyncTasks]
  )

  // The work this connection has running beyond the turn, for the "N running"
  // chip on the transcript's live activity row.
  // The one that is there while another is picked for the next message.
  const runsAgent = nextAgent === null ? composerAgent : sessionAgent
  const runsAgentName = getAgentLabel(runsAgent)
  const liveRuns = useMemo<LiveRunsSource>(
    () => ({
      connectionId: conn.connectionId,
      asyncTasks: conn.asyncTasks,
      backgroundTasks: conn.backgroundTasks,
      delegatedChildren: conn.delegatedChildren,
      onStopAsyncTask: handleStopAsyncTask,
      agentName: runsAgentName,
    }),
    [
      conn.connectionId,
      conn.asyncTasks,
      conn.backgroundTasks,
      conn.delegatedChildren,
      handleStopAsyncTask,
      runsAgentName,
    ]
  )
  // The connection a notice in the transcript may reconnect.
  const ownsConnection = conn.connectionId !== null && !conn.isViewer
  const ownConnection = useMemo<OwnConnection | null>(
    () =>
      ownsConnection
        ? { contextKey, conversationId: effectiveConversationId }
        : null,
    [ownsConnection, contextKey, effectiveConversationId]
  )

  /** Turn Claude Code's Remote Control off the way the user would: by sending
   *  `/remote-control off`, which the adapter answers itself. */
  const handleRemoteControlOff = useCallback(() => {
    const command = "/remote-control off"
    handleSend({
      blocks: [{ type: "text", text: command }],
      displayText: command,
    })
  }, [handleSend])

  // The initial message goes out under the same readiness rule the tab view's
  // queue flush uses: connected, to THIS agent, at THIS cwd — a connection still
  // settling onto either would take the message to the wrong place. A
  // connection that fails instead hands the message back to the composer, so
  // it is never silently lost.
  const initialSendRef = useRef(initialSend)
  const initialSendDoneRef = useRef(false)
  const connectionReady =
    !connIsForOtherAgent &&
    (nextAgent !== null
      ? // It takes the conversation along, whatever that is connected to.
        !turnRuns
      : isConnectionReady(
          sendStatus,
          conn.connectedWorkingDir,
          workingDir,
          conn.agentType,
          composerAgent
        ))
  useEffect(() => {
    const pending = initialSendRef.current
    if (!pending || initialSendDoneRef.current) return
    if (connStatus === "error") {
      initialSendDoneRef.current = true
      setComposerHandBacks((queued) => [
        ...queued,
        { handBack: pending.draft.blocks },
      ])
      onInitialSendConsumed?.()
      return
    }
    if (!connectionReady || selectorsLoading) return
    initialSendDoneRef.current = true
    // Same rule as the composer's own send: a standalone mode applies only
    // where the agent has no config options — where it does, its mode is one
    // of them, already set at connect, and a (legacy) saved mode id pushed on
    // top would override the mode the message was written for.
    handleSend(
      pending.draft,
      pending.modeId ??
        (connectionConfigOptions.length === 0 ? selectedModeId : null)
    )
    onInitialSendConsumed?.()
  }, [
    connStatus,
    connectionConfigOptions.length,
    connectionReady,
    handleSend,
    onInitialSendConsumed,
    selectedModeId,
    selectorsLoading,
  ])

  // Arrow-key history source, read lazily on the first Up/Down (see
  // `MessageInput.getSentHistory`) so streaming tokens cost nothing here.
  const getSentHistory = useCallback(
    () =>
      userPromptHistory(
        userTurnsOfTimeline(
          selectTimelineView(
            useConversationRuntimeStore.getState(),
            effectiveConversationId
          )
        )
      ),
    [effectiveConversationId]
  )

  const isDraft = dbConversationId == null
  // Draft cards can change agents, during connection startup too, unless their
  // host fixes the agent. With a conversation, another agent is one to go on
  // with from the next message (`useAgentSwitch`).
  const canSwitchAgent = isDraft && onAgentTypeChange != null
  useAgentFallback(agentType, onAgentTypeChange, canSwitchAgent)
  const agentPickerError = agentAnswering
    ? null
    : (agentBlockedMessage ?? (nextAgent === null ? autoConnectError : null))
  // Asked by the agent before another one was picked, it is no matter of the
  // settings of that one.
  const trustRequest = nextAgent === null ? openTrust : null
  const openAgentsSettings = useCallback(() => {
    openSettingsWindow("agents", { agentType: composerAgent }).catch((err) => {
      console.error("[CanvasCard] failed to open settings window:", err)
    })
  }, [composerAgent])
  const switchPicker = agentSwitch.picker
  const agentPicker = useMemo<ComposerAgentPicker>(
    () => ({
      ...(isDraft
        ? {
            onSelect: (next: AgentType) => onAgentTypeChange?.(next),
            locked: !canSwitchAgent,
          }
        : switchPicker),
      turnRuns,
      error: agentPickerError,
      noneEnabled: noAgentEnabled,
      onOpenAgentsSettings: openAgentsSettings,
      source: composerSource.menu,
      sourceBlocked,
      signInForModels: modelsNeedSignIn
        ? (signInForModels ?? openAgentsSettings)
        : signInForModels,
      trust: trustRequest && {
        request: trustRequest,
        onRespond: handleRespondRequest,
      },
    }),
    [
      trustRequest,
      handleRespondRequest,
      agentPickerError,
      noAgentEnabled,
      canSwitchAgent,
      isDraft,
      switchPicker,
      turnRuns,
      composerSource.menu,
      sourceBlocked,
      modelsNeedSignIn,
      onAgentTypeChange,
      openAgentsSettings,
      signInForModels,
    ]
  )
  // Messages that didn't reach the agent wait over the composer for the user
  // to send them again. No queue here, so not during a turn.
  const unsentPrompts = useUnsentPrompts(
    dbConversationId,
    effectiveConversationId
  )
  const nothingAsked =
    !selectorsLoading && !nextAgentBlocked && !agentSwitch.held
  const canSendAgain =
    !connIsForOtherAgent && sendStatus === "connected" && nothingAsked
  const sendAgain = useCallback(
    (
      draft: PromptDraft,
      draftModeId: string | null,
      sent: SentBefore | undefined
    ) => handleSend(draft, draftModeId, { sent }),
    [handleSend]
  )
  // Going on with a last turn that Codeg's closing cut off.
  const sendContinue = useCallback(
    (draft: PromptDraft) =>
      handleSend(
        draft,
        connectionConfigOptions.length === 0 ? selectedModeId : null,
        { continuesCutOff: true }
      ),
    [connectionConfigOptions.length, handleSend, selectedModeId]
  )
  const continueCutOff = useContinueCutOff({
    conversationId: dbConversationId,
    loadedRow: detail?.summary,
    sessionId: externalId,
    conn,
    ready: connectionReady && !selectorsLoading,
    held:
      workingDir == null ||
      sourceHeld ||
      awaitingHistoricalSessionId ||
      detailError != null ||
      acpLoadError != null ||
      // Sending that one again goes on as well: one way to choose, not two.
      unsentPrompts.some(mayHaveBegunTurn) ||
      // It is that one the user goes on with.
      nextAgent !== null,
    connect: handleFocus,
    send: sendContinue,
  })
  // Nothing to run it on: asked for over the composer, and settled there.
  const needed = useSourceNeeded({
    agentType: composerAgent,
    contextKey,
    conversationId: dbConversationId,
    folderId: boundFolderId,
    composer: composerSource,
    enabled: !agentMissing && !(noAgentEnabled && isDraft),
    ready: connectionReady && nothingAsked,
    failed:
      nextAgent === null &&
      (autoConnectError !== null || connStatus === "error"),
  })
  const composerNotices = useMemo(
    () => (
      <>
        {dbConversationId != null ? (
          <>
            <ConversationStopCard
              conversationId={dbConversationId}
              agentType={agentType}
              folderId={boundFolderId}
              onAskMode={askForMode}
            />
            <UnsettledMessageCard
              conversationId={dbConversationId}
              runtimeConversationId={effectiveConversationId}
              agentType={agentType}
              onPutBack={putUnsentBack}
            />
          </>
        ) : null}
        {needed.card}
        {trustNotice ?? (needed.onSendHeld ? null : readinessNotice)}
        {dbConversationId != null ? (
          <UnsentPromptList
            owner={dbConversationId}
            prompts={unsentPrompts}
            canSend={canSendAgain}
            behindCutOff={continueCutOff !== null}
            onSend={sendAgain}
            onPutBack={putUnsentBack}
          />
        ) : null}
      </>
    ),
    [
      agentType,
      askForMode,
      boundFolderId,
      canSendAgain,
      continueCutOff,
      dbConversationId,
      effectiveConversationId,
      needed.card,
      needed.onSendHeld,
      putUnsentBack,
      readinessNotice,
      sendAgain,
      trustNotice,
      unsentPrompts,
    ]
  )

  return (
    <div className={cn("flex h-full min-h-0 w-full flex-col", className)}>
      {/* `nowheel` keeps the transcript's own scroll from being eaten by the
          canvas zoom. Dragging is already confined to the card's title bar by
          the node's `dragHandle`, so the body needs no `nodrag` — and must not
          have one, or it would be one more thing to remember for every child
          added here later. */}
      <div className="nowheel flex min-h-0 flex-1 flex-col">
        <ConversationShell
          status={composerStatus}
          promptCapabilities={promptCapabilities}
          defaultPath={workingDir}
          agentName={runsAgentName}
          claudeApiRetry={conn.claudeApiRetry}
          sessionFailures={conn.sessionFailures}
          onSessionFailureDismiss={handleSessionFailureDismiss}
          remoteControl={connIsForOtherAgent ? null : conn.remoteControl}
          onRemoteControlOff={
            // It is a message, which would take the conversation to another
            // agent picked for that, and end it there.
            conn.connectionId !== null && !conn.isViewer && nextAgent === null
              ? handleRemoteControlOff
              : undefined
          }
          requests={openRequests}
          requestConversationId={effectiveConversationId}
          onRespondRequest={handleRespondRequest}
          onFocus={connectForMessage}
          onSend={handleSend}
          onCancel={handleCancel}
          admitting={admitting}
          modes={connectionModes}
          configOptions={connectionConfigOptions}
          modeLoading={settingsLoading}
          configOptionsLoading={settingsLoading}
          selectorsLoading={selectorsLoading}
          selectedModeId={selectedModeId}
          onModeChange={handleModeChange}
          onConfigOptionChange={handleConfigOptionChange}
          agentType={runsAgent}
          nextAgent={nextAgent}
          agentPicker={agentPicker}
          notices={composerNotices}
          availableCommands={composerCommands ?? []}
          promptSuggestion={
            connIsForOtherAgent || nextAgent !== null
              ? null
              : conn.promptSuggestion
          }
          onSendHeld={agentSwitch.onSendHeld ?? needed.onSendHeld}
          onAttachmentsHeld={onAttachmentsHeld}
          draftStorageKey={draftStorageKey}
          injectContent={composerHandBacks[0] ?? null}
          onInjectConsumed={handleComposerHandBackConsumed}
          getSentHistory={getSentHistory}
          // The card's own connection key doubles as its composer scope: the
          // context-usage ring and connection dot in the picker row read it as
          // a contextKey (they showed nothing at all while it was undefined).
          attachmentTabId={contextKey}
          folderPickerOverride={folderPickerOverride}
          isActive={isActive}
        >
          <OwnConnectionProvider value={ownConnection}>
            <MessageListView
              conversationId={effectiveConversationId}
              // The card's own cwd, which it already knows before any
              // conversation row exists — a draft's first reply has no persisted
              // detail to derive a folder from, so without this its screenshots
              // stay unresolved until a later refetch. `undefined` (never a
              // wrong guess) leaves MessageListView's folder fallback in place.
              imageRoot={workingDir}
              agentType={agentType}
              availableCommands={connectionCommands}
              connStatus={connStatus}
              isActive={isActive}
              sendSignal={sendSignal}
              detailLoading={detailLoading}
              detailError={detailError}
              acpLoadError={acpLoadError}
              hideEmptyState={isDraft}
              onSaveNoteSelection={onSaveSelectionAsNote}
              checksOpenInPanel={checksOpenInPanel}
              takesJumps={takesJumps}
              liveRuns={liveRuns}
              stopped={stopped}
              continueCutOff={continueCutOff}
            />
          </OwnConnectionProvider>
        </ConversationShell>
        {readinessDialogs}
        {needed.dialogs}
        {agentSwitch.dialogs}
      </div>
    </div>
  )
}
