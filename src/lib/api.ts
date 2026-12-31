import {
  getActiveRemoteConnectionId,
  getShellTransport,
  getServerBaseUrl,
  getTransport,
  isDesktop,
  isRemoteDesktopMode,
  notifyRemoteDesktopUnauthorized,
} from "./transport"
import {
  codegAuthHeaders,
  getCodegToken,
  unauthorizedSource,
} from "./transport/web-auth"
import type { CallOptions } from "./transport/types"
import { notifyWebUnauthorized } from "./transport/web-connection-store"
import { isRelayEmbedded } from "./relay/embedded"
import { shellUpload, type ShellUploadRequest } from "./relay/shell-upload"
import { openAppPath, opensAppPagesInPlace } from "./relay/open-app-path"
import { randomUUID } from "./utils"
import { getCurrentEffectiveAppLocale } from "./i18n"
import { openInMobileSettings } from "./mobile-settings-opener"
import {
  DEFAULT_FORGE_COMMENT_PAGE_SIZE,
  DEFAULT_FORGE_FILES_PAGE_SIZE,
  DEFAULT_FORGE_PAGE_SIZE,
} from "./forge-list-prefs"
import { isUnsupportedCommandError } from "./harness/errors"
import { TurnBusyError, isTurnInProgressRejection } from "./turn-busy"
import { asRewindRefusedError } from "./rewind-refused"
import { asConnectionReplacedError } from "./connection-replaced"
import { asConversationMovedError } from "./conversation-moved"
import { isConnectionGoneError } from "./connection-teardown"
import {
  DeliveryUnknownError,
  asDeliveryUnknownError,
  isAnswerLost,
} from "./prompt-delivery"
import {
  admittedOrThrow,
  feedbackItemOrThrow,
  permissionAnswerOrThrow,
  readFeedbackOutcome,
  readPermissionSettlement,
  readPromptOutcome,
} from "./extensions/acp-compat"
import type {
  AgentInstanceId,
  GoalAction,
  ItemId,
  TurnId,
} from "./agent-contract"
import type { CollabAtWork, CollabTree } from "./collab"
import type { FolderThemeColor } from "./theme-presets"
import type { FollowUpIntent } from "./task-follow-up"
import type {
  SrnAccountState,
  SrnAccountSummary,
  SrnCheckTrigger,
  SrnSignOutResult,
} from "./srn-account/types"
import type {
  CardClick,
  MessageCheck,
  AgentType,
  CliAccessStatus,
  CliToolStatus,
  DelegationAgentDefaults,
  AgentOptionsSnapshot,
  AssistantInfo,
  AskAnswerOutcome,
  AskPlanDecision,
  ConversationTarget,
  DispatchInfo,
  DispatchMode,
  ItemActResult,
  ItemInfo,
  PersonalAgentDraft,
  PersonalAgentFile,
  PersonalAgentInfo,
  PersonalAgentSnapshot,
  PersonalAgentApplied,
  PersonalAgentOutputDoc,
  RosterAct,
  RosterEntry,
  StepLine,
  BotCreateDraft,
  BotDeleteOptions,
  BotImpact,
  BotMade,
  PersonalAgentSettingChange,
  PersonalAgentPresence,
  ProposalRule,
  ProposalRuleView,
  PersonalAgentHistoryResults,
  PersonalAgentHistoryScope,
  PersonalAgentGrades,
  PersonalAgentHistoryStatus,
  PersonalAgentProfile,
  PersonalAgentProfileOp,
  PersonalAgentToday,
  PersonalAgentActivity,
  Routine,
  RoutineAction,
  RoutineDraft,
  RoutineRun,
  PersonalAgentMeetProject,
  PersonalAgentChoicePick,
  PersonalAgentStats,
  TimelineChanges,
  TimelineCursor,
  TimelinePage,
  ThreadView,
  TimelineRow,
  Automation,
  AutomationRun,
  AutomationDraft,
  DeepSeekCatalogModel,
  DeepSeekModelCatalog,
  DeepSeekProviderRoute,
  DeepSeekProviderRoutes,
  ForgeAutoScanReport,
  ForgeAutoStatus,
  ForgeApproveResult,
  ForgeChangeDetail,
  ForgeCheckSummaryList,
  ForgeChangedFileList,
  ForgeComment,
  ForgeCreateResult,
  ForgeCommentList,
  ForgeIdentity,
  ForgeIssueList,
  ForgeIssueRow,
  ForgeIssuesCreateResult,
  ForgeIssuesTaskDraftInput,
  ForgeLabelList,
  ForgeMergeMethod,
  ForgeMergeOptions,
  ForgePanelSettings,
  ForgeRemote,
  ForgeImage,
  ForgeSettingsStore,
  ForgeSort,
  ForgeStateAction,
  ForgeTab,
  ForgeTaskDraftInput,
  ForgeTaskLink,
  WorkTask,
  WorkTaskChangedFile,
  WorkTaskConfig,
  WorkTaskDraft,
  WorkTaskEvent,
  WorkTaskFolderSettings,
  WorkTaskGuideDelivery,
  WorkTaskTemplate,
  WorkTaskUncommittedFile,
  ConversationSummary,
  ConversationDetail,
  DbConversationDetail,
  FolderInfo,
  FollowedConversation,
  AgentStats,
  SidebarData,
  ConnectionInfo,
  LiveSessionSnapshot,
  FeedbackItem,
  FeedbackSubmitOutcome,
  PermissionSettlement,
  PromptDelivery,
  PromptHandle,
  PromptOriginal,
  PromptReroute,
  PromptSendAnswer,
  PromptSendOutcome,
  QuestionAnswer,
  PlanApprovalAnswer,
  AcpAgentInfo,
  AcpAgentStatus,
  AgentLatestRelease,
  AgentDiagnosticsReport,
  GrokStructuredConfig,
  CodexSandboxStructuredConfig,
  CursorStructuredConfig,
  CursorAuthStatus,
  CursorModelsResult,
  QoderAuthStatus,
  CodexModelInfo,
  CodexCatalogLookup,
  CodexCatalogRequest,
  CodexPlanPreview,
  ProviderModelList,
  ProviderModelsRequest,
  CodexCatalogStatus,
  CodexEndpointCatalogView,
  AgentSkillScope,
  AgentSkillLayout,
  AgentSkillItem,
  AgentSkillsListResult,
  AgentSkillContent,
  ExpertListItem,
  ExpertInstallStatus,
  LinkOp,
  LinkOpResult,
  ScienceListItem,
  CustomSkillItem,
  CustomDeleteResult,
  CustomImportResult,
  FolderHistoryEntry,
  FolderDetail,
  FolderGroupDetail,
  ConversationBranchTag,
  ConversationTagDetail,
  SidebarLayoutEntry,
  FolderLinkDetail,
  FolderLinkPlan,
  FolderLinkRequestItem,
  CanvasBoard,
  CanvasBoardSummary,
  CanvasMutation,
  CanvasNode,
  CanvasNodeKind,
  CanvasNodeMovePayload,
  CanvasSnapshot,
  CreateChatConversationResult,
  CreateChatDirResult,
  WorktreeResolution,
  GitWorktreeRemoval,
  DbConversationSummary,
  InboxSummary,
  MoveConversationsResult,
  ImportResult,
  ImportSelectedResult,
  ScanResult,
  SelectedSessionKey,
  OpenedTab,
  OpenedTabsSnapshot,
  SaveTabsOutcome,
  GitBlobBase64,
  GitStatusEntry,
  GitBranchList,
  GitHeadInfo,
  GitPullResult,
  GitPushResult,
  GitPushInfo,
  GitMergeResult,
  GitRebaseResult,
  GitResetMode,
  GitConflictFileVersions,
  GitCommitResult,
  CommitMessageSettings,
  GeneratedCommitMessage,
  GeneratedPrText,
  PrTextSettings,
  GitRemote,
  GitStashEntry,
  PreflightResult,
  FolderCommand,
  TerminalInfo,
  TerminalSnapshot,
  PromptInputBlock,
  FileTreeNode,
  WorkspaceFileEntry,
  DirectoryEntry,
  DirectoryItem,
  UploadAttachmentResult,
  FilePreviewContent,
  FileEditContent,
  FileSaveResult,
  WorkspaceSnapshotResponse,
  GitLogResult,
  GitLogFileChange,
  AvailableTerminalShells,
  SystemLanguageSettings,
  SystemProxySettings,
  CloseRequestPayload,
  CloseWindowBehavior,
  SystemCloseBehaviorSettingsView,
  SystemRenderingSettings,
  SystemAutostartSettings,
  SystemTerminalSettings,
  LogSettings,
  LogSettingsView,
  LogRecord,
  LogFileInfo,
  GitCredentials,
  GitDetectResult,
  PackageManagerInfo,
  HyperframesSkillAgent,
  GitSettings,
  GitHubAccountsSettings,
  GitHubTokenValidation,
  McpAppType,
  LocalMcpScan,
  LocalMcpServer,
  McpMarketplaceProvider,
  McpMarketplaceItem,
  McpMarketplaceServerDetail,
  ChatChannelInfo,
  ChannelStatusInfo,
  ChatChannelMessageLog,
  WebhookConfig,
  OpencodePluginList,
  OpenCodeCatalogProvider,
  OpenCodeConnectKeyRequest,
  OpenCodeCredentialChange,
  OpenCodeIntegration,
  QuickMessage,
  OfficecliInfo,
  OfficecliSkill,
  SkillSyncReport,
  StopReply,
  TokenUsageFacets,
  TokenUsageFilter,
  TokenUsageReport,
  TokenUsageSyncResult,
  TokenUsageSyncStatus,
  UsageLimitsSettings,
  UsageLimitsSnapshot,
} from "./types"

export async function listConversations(params?: {
  agent_type?: AgentType | null
  search?: string | null
  sort_by?: string | null
  folder_path?: string | null
}): Promise<ConversationSummary[]> {
  return getTransport().call("list_conversations", {
    agentType: params?.agent_type ?? null,
    search: params?.search ?? null,
    sortBy: params?.sort_by ?? null,
    folderPath: params?.folder_path ?? null,
  })
}

export async function getConversation(
  agentType: AgentType,
  conversationId: string
): Promise<ConversationDetail> {
  return getTransport().call("get_conversation", { agentType, conversationId })
}

export async function listFolders(): Promise<FolderInfo[]> {
  return getTransport().call("list_folders")
}

export async function getStats(): Promise<AgentStats> {
  return getTransport().call("get_stats")
}

export async function getSidebarData(): Promise<SidebarData> {
  return getTransport().call("get_sidebar_data")
}

// ACP commands

/** What one ask for a connect waits. The server answers sooner, if only that
 *  the agent is still starting (`connect_requests.rs`): longer than this, and
 *  the answer is lost. */
const CONNECT_ANSWER_MS = 25_000

/** One connect, for the caller that may ask for it more than once. */
export interface ConnectAsk {
  /** Names it for the server: asked for again, it is found, not repeated. */
  requestId: string
  /** Ends it: the caller no longer wants the connection. Tauri can't end a
   *  connect, and still answers with the connection. */
  signal: AbortSignal
  /** Open what the conversation runs on, whatever agent, session and source
   *  the caller remembers; the answer names it. Without, a connect with
   *  another agent than the conversation's is refused. */
  follow?: boolean
}

export interface OpenedConnection {
  connectionId: string
  /** This connect started it; `false` for one that was open already. */
  started: boolean
  /** What it runs on. An older server doesn't tell, nor does the desktop app
   *  unless asked to follow the conversation: then it is the agent asked
   *  for. */
  agentType?: AgentType
  agentInstance?: AgentInstanceId
}

/**
 * Open the connection a conversation runs on, or find the one it has. Over a
 * network it fails only when the server says so: a lost answer is asked for
 * again, and an agent that takes long to start is waited for.
 */
export async function acpConnect(
  agentType: AgentType,
  workingDir?: string,
  sessionId?: string,
  preferredModeId?: string | null,
  preferredConfigValues?: Record<string, string> | null,
  /** The existing conversation this connect opens (a real row id). Its own
   *  stored selection then wins over the preferences above, which are only
   *  the new-conversation default (codeg#1179). */
  conversationId?: number | null,
  /** The source (`kind` or `kind@slug`) a new conversation starts on; none:
   *  the one the rules pick. A conversation that has a row runs on the one it
   *  recorded, and a different one is refused. */
  agentInstance?: string | null,
  ask?: ConnectAsk
): Promise<OpenedConnection> {
  const transport = getTransport()
  const args = {
    agentType,
    workingDir: workingDir ?? null,
    sessionId: sessionId ?? null,
    preferredModeId: preferredModeId ?? null,
    preferredConfigValues: preferredConfigValues ?? null,
    conversationId: conversationId ?? null,
    agentInstance: agentInstance ?? null,
    ...(ask?.follow ? { follow: true } : {}),
  }
  const once = async (): Promise<OpenedConnection> => {
    const answer = await transport.call<string | OpenedConnection>(
      "acp_connect",
      args
    )
    return typeof answer === "string"
      ? { connectionId: answer, started: true }
      : answer
  }
  // Its own backend always answers.
  if (isDesktop() && getActiveRemoteConnectionId() === null) return once()
  const requestId = ask?.requestId ?? randomUUID()
  const signal = ask?.signal
  try {
    for (;;) {
      const answer = await transport.call<
        OpenedConnection | { starting: true }
      >(
        "acp_open_connection",
        { ...args, requestId },
        { untilAnswered: true, timeoutMs: CONNECT_ANSWER_MS, signal }
      )
      if (!("starting" in answer)) return answer
    }
  } catch (error) {
    // An older server can't tell a repeated connect from another one.
    if (isUnsupportedCommandError(error)) return once()
    if (signal?.aborted && error === signal.reason) {
      // The server may have started it, or be about to.
      void transport
        .call(
          "acp_abandon_connect",
          { requestId },
          { untilAnswered: true, timeoutMs: CONNECT_ANSWER_MS }
        )
        .catch(() => {})
    }
    throw error
  }
}

/**
 * Record the composer's pending mode pick on a connection — never sent to the
 * agent; the tab applies it at its next send. `initial` = a draft's one-time
 * hand-over at its first send: applied only while no pick was made on the
 * connection. Resolves to whether it applied.
 */
export async function acpSetComposerMode(
  connectionId: string,
  modeId: string | null,
  initial = false
): Promise<boolean> {
  return getTransport().call("acp_set_composer_mode", {
    connectionId,
    modeId,
    initial,
  })
}

/**
 * Drop inline image bytes from blocks whose bytes already live server-side.
 *
 * Web / remote-workspace mode uploads each composed image through
 * `/upload_attachment` and keeps the base64 ONLY for the local thumbnail /
 * optimistic bubble / queue-edit restore; the sent block carries an empty
 * payload plus the uploaded file's `file://` uri, and the backend re-inlines
 * the bytes right before dispatch (`acp::prompt_hydration`). Without this
 * strip, a couple of screenshots of base64 in the `/acp_prompt` JSON body
 * would blow axum's 2 MiB `DefaultBodyLimit` and 413 the send.
 *
 * `shouldStrip` is false on a local desktop workspace (Tauri IPC has no body
 * limit, and an image there is never uploaded to be hydrated back), so those
 * blocks pass through byte-identical. Under `shouldStrip`, a `file://` uri on an image
 * block can only have come from an upload — every web/remote attach path
 * routes through `/upload_attachment` first — so uri presence is the marker.
 * Pure; exported for tests.
 */
export function stripUploadedImagePayloads(
  blocks: PromptInputBlock[],
  shouldStrip: boolean
): PromptInputBlock[] {
  if (!shouldStrip) return blocks
  return blocks.map((block) => {
    if (
      block.type === "image" &&
      block.data.length > 0 &&
      block.uri?.startsWith("file://")
    ) {
      return { ...block, data: "" }
    }
    if (
      block.type === "resource" &&
      typeof block.blob === "string" &&
      block.blob.length > 0 &&
      (block.mime_type?.startsWith("image/") ?? false) &&
      block.uri.startsWith("file://")
    ) {
      // The embedded-blob shape used for agents that reject native image
      // blocks (e.g. Grok). Same marker contract: empty blob + uploads uri.
      return { ...block, blob: "" }
    }
    return block
  })
}

/** An edited message's rewind target, riding on its own prompt: the backend
 *  cuts the agent's session back to just before the message it replaces and
 *  admits the prompt in the same step ("edit and resend"). The message is
 *  named by its transcript item — the `user_message` being replaced, which
 *  the backend maps to the agent's own rewind point — and checked by its
 *  text. */
export interface PromptRewindTarget {
  itemId: ItemId
  text: string
  /** Put the files back to before the message, too. Only where the session
   *  rewinds files (`ConnectionState.rewindsFiles`). */
  restoreFiles?: boolean
}

/** What the sender hears while its message waits for an answer, and how it
 *  ends the waiting. */
export interface PromptSendWatch {
  /** Ends it: the message isn't sent again. It may have arrived all the same
   *  (`acpPromptsSent`). A server that can't be asked about it was sent it once
   *  anyway, and so was the page's own backend: there this does nothing. */
  signal?: AbortSignal
  /** Whether nobody waits any more: the message was settled another way, or
   *  its conversation closed. What still comes back is no news then. */
  isOver?: () => boolean
  /** The server says nothing for a while (`true`), and then something again. */
  onSilence?: (silent: boolean) => void
  /** An older server, which keeps no record of messages: this one goes out
   *  once, whatever becomes of the answer, and can't be asked about. Called
   *  before it goes. */
  onNoRecord?: () => void
}

/** What a prompt is sent with, besides its blocks. */
interface PromptSendOptions {
  folderId?: number | null
  conversationId?: number | null
  clientMessageId?: string | null
  rewind?: PromptRewindTarget | null
  promptHandle?: PromptHandle | null
  continuesCutOff?: boolean
  watch?: PromptSendWatch
}

/** Whether the page talks to its own backend, which always answers. */
function hasOwnBackend(): boolean {
  return isDesktop() && getActiveRemoteConnectionId() === null
}

/** How long a message whose answer got lost is sent again under its id. One
 *  typed longer ago may no longer fit: after that it is only asked about
 *  (`acpPromptsSent`). */
const REPEAT_FOR_MS = 30 * 60_000
/** What one ask waits. The server answers within 10 s, if only that the
 *  message is still being sent: longer than this, and the answer is lost. */
const MESSAGE_ANSWER_MS = 25_000
/** A little longer than the server takes to answer. */
const SILENCE_MS = 12_000

/** For a call that is known to the server by an id: until it is answered. */
function untilAnswered(): CallOptions & { repeatUntil: number } {
  return {
    untilAnswered: true,
    timeoutMs: MESSAGE_ANSWER_MS,
    repeatUntil: Date.now() + REPEAT_FOR_MS,
  }
}

/**
 * Send a prompt and read what the backend did with it (`PromptSendOutcome`):
 * `admitted`, `rerouted` (admitted but not consumed — queue the handle) or
 * `denied` (an extension refused; nothing changed). The rejections are the
 * ones `acpPrompt` documents. `promptHandle` sends a queued admission instead
 * of `blocks`; it cannot ride with `rewind`. `continuesCutOff` goes out only
 * while the conversation's last turn still waits to be continued
 * (`alreadyContinued` otherwise). Without a connection (`null`) the backend
 * opens the one the conversation goes on with, by its id.
 *
 * Over a network a message with a `clientMessageId` is sent again under it
 * while no answer comes, which tells what became of it and never sends it
 * twice. It then fails only by the server's word, or as unanswered
 * (`isAnswerLost`) after half an hour. `call` is for a server that can't do
 * that, and for the page's own backend: there it goes out once.
 */
export async function acpPromptOutcome(
  connectionId: string | null,
  blocks: PromptInputBlock[],
  opts: PromptSendOptions = {},
  call?: CallOptions
): Promise<PromptSendOutcome> {
  const { clientMessageId, watch } = opts
  if (clientMessageId && !hasOwnBackend()) {
    try {
      return await sendUntilAnswered(connectionId, blocks, {
        ...opts,
        clientMessageId,
      })
    } catch (error) {
      if (!isUnsupportedCommandError(error) || watch?.signal?.aborted) {
        throw error
      }
      watch?.onNoRecord?.()
    }
  }
  return readPromptOutcome(
    await sendPrompt("acp_prompt", connectionId, blocks, opts, call)
  )
}

async function sendUntilAnswered(
  connectionId: string | null,
  blocks: PromptInputBlock[],
  opts: PromptSendOptions & { clientMessageId: string }
): Promise<PromptSendOutcome> {
  const { onSilence, signal } = opts.watch ?? {}
  const call = { ...untilAnswered(), signal }
  for (;;) {
    let silent = false
    const silence = setTimeout(() => {
      silent = true
      onSilence?.(true)
    }, SILENCE_MS)
    let answer: PromptSendAnswer
    try {
      answer = await acpSendPrompt(connectionId, blocks, opts, call)
    } finally {
      // Ended without an answer, the wait for one goes on.
      if (!signal?.aborted) {
        clearTimeout(silence)
        if (silent) onSilence?.(false)
      }
    }
    if ("kind" in answer) return answer
    if ("unknown" in answer) throw new DeliveryUnknownError()
    if (Date.now() >= call.repeatUntil) {
      throw new DOMException("The message is still being sent", "TimeoutError")
    }
  }
}

/** Send a prompt by `command`: its answer, unread. */
async function sendPrompt(
  command: "acp_prompt" | "acp_send_prompt",
  connectionId: string | null,
  blocks: PromptInputBlock[],
  opts: PromptSendOptions,
  call?: CallOptions
): Promise<unknown> {
  try {
    return await getTransport().call<unknown>(
      command,
      {
        connectionId,
        // Strip in every mode where the prompt leaves through an HTTP body:
        // pure web (`!isDesktop`) and desktop-attached-to-remote-workspace.
        blocks: stripUploadedImagePayloads(
          blocks,
          !isDesktop() || getActiveRemoteConnectionId() !== null
        ),
        folderId: opts.folderId ?? null,
        conversationId: opts.conversationId ?? null,
        clientMessageId: opts.clientMessageId ?? null,
        ...(opts.rewind ? { rewind: opts.rewind } : {}),
        ...(opts.promptHandle ? { promptHandle: opts.promptHandle } : {}),
        ...(opts.continuesCutOff ? { continuesCutOff: true } : {}),
      },
      call
    )
  } catch (e) {
    if (isTurnInProgressRejection(e)) throw new TurnBusyError()
    throw (
      asConversationMovedError(e) ??
      asConnectionReplacedError(e) ??
      asRewindRefusedError(e) ??
      asDeliveryUnknownError(e) ??
      e
    )
  }
}

/**
 * `acpPromptOutcome` for a client on a network, which can lose the answer: a
 * server answers within seconds, if need be that the message is still being
 * sent, and one asked again under the same `clientMessageId` tells what became
 * of that message instead of sending it twice. Rejects as `acpPromptOutcome`;
 * a message that was refused may be sent again under its id.
 */
export async function acpSendPrompt(
  connectionId: string | null,
  blocks: PromptInputBlock[],
  opts: PromptSendOptions & { clientMessageId: string },
  call?: CallOptions
): Promise<PromptSendAnswer> {
  const answer = await sendPrompt(
    "acp_send_prompt",
    connectionId,
    blocks,
    opts,
    call
  )
  if (answer && typeof answer === "object") {
    if ("sending" in answer) return { sending: true }
    if ("unknown" in answer) return { unknown: true }
  }
  return readPromptOutcome(answer)
}

/** What is known of the messages with the client ids `ids`. Asking sends
 *  nothing. */
export async function acpPromptsSent(
  ids: string[],
  call?: CallOptions
): Promise<Record<string, PromptDelivery>> {
  return getTransport().call<Record<string, PromptDelivery>>(
    "acp_prompts_sent",
    { ids },
    call
  )
}

/**
 * Send a prompt; resolves once it went out. Rejects with `TurnBusyError`
 * (a turn is in flight: queue the draft), `ConversationMovedError`,
 * `ConnectionReplacedError`, `RewindRefusedError`, `PromptDeniedError` (an
 * extension refused it), or the backend's error. A rerouted prompt rejects as
 * `TurnBusyError` until the composer queues handles (see `admittedOrThrow`).
 */
export async function acpPrompt(
  connectionId: string,
  blocks: PromptInputBlock[],
  folderId: number | null = null,
  conversationId: number | null = null,
  clientMessageId: string | null = null,
  rewind: PromptRewindTarget | null = null
): Promise<void> {
  const outcome = await acpPromptOutcome(connectionId, blocks, {
    folderId,
    conversationId,
    clientMessageId,
    rewind,
  })
  admittedOrThrow(outcome)
}

export async function acpSetMode(
  connectionId: string,
  modeId: string
): Promise<void> {
  return getTransport().call("acp_set_mode", { connectionId, modeId })
}

/** Resolves to `false` when nobody took it: the agent takes it between turns
 *  only and one runs, or the connection ended first. An older server says
 *  nothing (`null`). */
export async function acpSetConfigOption(
  connectionId: string,
  configId: string,
  valueId: string,
  options?: CallOptions
): Promise<boolean | null> {
  return getTransport().call(
    "acp_set_config_option",
    // Asked again (`untilAnswered`), the server sets it only once.
    { connectionId, configId, valueId, requestId: randomUUID() },
    options
  )
}

/** Pause, resume or clear the session's goal. The backend sources the sessionId
 *  from the live session, so only the connection + action are needed here. */
export async function acpGoalControl(
  connectionId: string,
  action: GoalAction
): Promise<void> {
  return getTransport().call("acp_goal_control", { connectionId, action })
}

export async function acpCancel(connectionId: string): Promise<void> {
  return getTransport().call("acp_cancel", { connectionId })
}

export interface ForkResult {
  forkedSessionId: string
  originalSessionId: string
  siblingConversationId: number
}

export async function acpFork(
  connectionId: string,
  // Linkage for a conversation opened from history: its connection resumed via
  // session_id but the row isn't bound to the connection until the first prompt
  // fires, and forking from a rendered turn needs no prompt at all. Passing
  // these lets the backend adopt the row so the fork doesn't reject as
  // unlinked. Ignored once the connection is already linked (a
  // new-conversation-then-fork). See `ConnectionManager::fork_session`.
  conversationId?: number | null,
  folderId?: number | null,
  // "Fork from here": the transcript turn to fork at. The UI always passes
  // one; omitting it forks at the tail, which the backend also falls back to
  // for a turn the agent cannot name — its call, see `resolve_fork_point`.
  forkFromTurnId?: TurnId | null
): Promise<ForkResult> {
  try {
    return await getTransport().call("acp_fork", {
      connectionId,
      conversationId: conversationId ?? null,
      folderId: folderId ?? null,
      forkFromTurnId: forkFromTurnId ?? null,
    })
  } catch (e) {
    // A fork is serialized with prompts on the backend: it returns
    // TurnInProgress while a turn is in flight. Surface it as TurnBusyError so
    // callers can treat it as transient (re-queue) rather than a fork failure.
    if (isTurnInProgressRejection(e)) throw new TurnBusyError()
    throw e
  }
}

/**
 * Stop one AIR async task (`_session/async_task/stop`).
 *
 * Resolves to the adapter's own verdict, NOT "the request went through": it
 * answers `false` for a task it declines to stop (unknown, already finished, or
 * a stop already in flight). The visible result — the task's terminal state and
 * the agent's acknowledgement — arrives on the session channel either way, so
 * callers use this only to avoid claiming they stopped something they didn't.
 */
export async function acpStopAsyncTask(
  connectionId: string,
  taskId: string
): Promise<boolean> {
  return getTransport().call("acp_stop_async_task", { connectionId, taskId })
}

/**
 * Answer a permission request and read whether the answer took effect
 * (`PermissionSettlement`): `settled`, `notFound` (the request is gone), or
 * `invalidState` (refused; the request stays open).
 */
export async function acpRespondPermissionSettlement(
  connectionId: string,
  requestId: string,
  optionId: string
): Promise<PermissionSettlement> {
  const raw = await getTransport().call<unknown>("acp_respond_permission", {
    connectionId,
    requestId,
    optionId,
  })
  return readPermissionSettlement(raw)
}

/**
 * Answer a permission request. Resolves when the card may go: the answer
 * took effect, or the request is already gone. Rejects with
 * `PermissionAnswerRefusedError` when the answer was refused and the request
 * is still open (the card stays), or with the backend's error.
 */
export async function acpRespondPermission(
  connectionId: string,
  requestId: string,
  optionId: string
): Promise<void> {
  return permissionAnswerOrThrow(
    await acpRespondPermissionSettlement(connectionId, requestId, optionId)
  )
}

/**
 * Submit the user's answer to a blocking `ask_user_question`. Resolves the
 * parked tool call on the backend, and the card goes on every client with the
 * transcript's `request.resolved`. Idempotent: answering an already-resolved /
 * unknown `questionId` is a no-op success.
 */
export async function acpAnswerQuestion(
  connectionId: string,
  questionId: string,
  answer: QuestionAnswer
): Promise<void> {
  return getTransport().call("acp_answer_question", {
    connectionId,
    questionId,
    answer,
  })
}

/**
 * Submit the user's decision on a blocking Grok `exit_plan_mode` approval
 * (approve / request-changes / abandon). Resolves the parked ext request on the
 * backend, and the card goes on every client with the transcript's
 * `request.resolved`. Idempotent: answering an already-resolved / unknown
 * `approvalId` is a no-op success.
 */
export async function acpAnswerPlanApproval(
  connectionId: string,
  approvalId: string,
  answer: PlanApprovalAnswer
): Promise<void> {
  return getTransport().call("acp_answer_plan_approval", {
    connectionId,
    approvalId,
    answer,
  })
}

export function acpDisconnect(connectionId: string): Promise<void>
export function acpDisconnect(
  connectionId: string,
  onlyIfIdle: true
): Promise<boolean>
export function acpDisconnect(
  connectionId: string,
  onlyIfIdle?: true
): Promise<void | boolean> {
  return getTransport().call(
    "acp_disconnect",
    onlyIfIdle ? { connectionId, onlyIfIdle } : { connectionId },
    // Answered at once, and opening the conversation again waits for it.
    { timeoutMs: 20_000 }
  )
}

export async function acpTouchConnection(
  connectionId: string
): Promise<boolean> {
  return getTransport().call("acp_touch_connection", { connectionId })
}

export async function acpListConnections(): Promise<ConnectionInfo[]> {
  return getTransport().call("acp_list_connections")
}

export async function acpGetSessionSnapshot(
  connectionId: string
): Promise<LiveSessionSnapshot | null> {
  return getTransport().call("acp_get_session_snapshot", { connectionId })
}

export async function acpGetSessionSnapshotByConversation(
  conversationId: number
): Promise<LiveSessionSnapshot | null> {
  return getTransport().call("acp_get_session_snapshot_by_conversation", {
    conversationId,
  })
}

/**
 * What a conversation runs on: its live connection, else the agent and source
 * it goes on with. `agentType` and `sessionId`, what the caller remembers, are
 * for an older server, which goes by them and finds only a live connection.
 * `null`: that found none, or the conversation is gone.
 */
export async function acpFollowConversation(
  conversationId: number,
  sessionId: string | undefined,
  agentType: AgentType,
  options?: CallOptions
): Promise<FollowedConversation | null> {
  return getTransport().call(
    "acp_find_connection_for_conversation",
    { conversationId, sessionId, agentType, follow: true },
    options
  )
}

export async function acpListAgents(): Promise<AcpAgentInfo[]> {
  return getTransport().call("acp_list_agents")
}

export async function acpGetAgentStatus(
  agentType: AgentType,
  options?: CallOptions
): Promise<AcpAgentStatus> {
  return getTransport().call("acp_get_agent_status", { agentType }, options)
}

// Run environment diagnostics for an agent (or a base env report when omitted).
// With a connection, the report starts with what Codeg knows of it.
export async function acpEnvDiagnostics(
  agentType?: AgentType,
  connectionId?: string
): Promise<AgentDiagnosticsReport> {
  return getTransport().call("acp_env_diagnostics", { agentType, connectionId })
}

/** For a download of some hundred MB, or npm on a slow line. The backend goes
 *  on without the request, so giving it up early would report a failure that
 *  isn't one and offer the button again while the install still runs. */
const INSTALL_ANSWER_MS = 30 * 60_000

export async function acpDownloadAgentBinary(
  agentType: AgentType,
  taskId: string,
  version?: string | null
): Promise<void> {
  return getTransport().call(
    "acp_download_agent_binary",
    { agentType, version: version ?? null, taskId },
    { timeoutMs: INSTALL_ANSWER_MS }
  )
}

/**
 * Upgrade an agent codeg launches but does not install (Kiro CLI) through the
 * vendor's own updater, streaming its output on the install topic. Resolves to
 * the version found afterwards — the same one when nothing newer existed.
 */
export async function acpUpdateSystemAgent(
  agentType: AgentType,
  taskId: string
): Promise<string | null> {
  // The updater downloads a whole build (Kiro's are 150–360 MB), and the
  // backend gives it up to 15 minutes (`SYSTEM_UPDATE_TIMEOUT`). Outlast that,
  // so a slow update ends with the backend's own answer instead of the default
  // 60 s web-call timeout — which would report a failure and free the Upgrade
  // button while the updater is still running.
  return getTransport().call(
    "acp_update_system_agent",
    { agentType, taskId },
    { timeoutMs: 16 * 60_000 }
  )
}

export async function acpInstallUvTool(taskId: string): Promise<void> {
  // uv install downloads + extracts the toolchain from GitHub; allow well
  // beyond the default 60s web-call timeout so slow networks don't surface a
  // spurious timeout while the backend is still streaming progress.
  return getTransport().call(
    "acp_install_uv_tool",
    { taskId },
    { timeoutMs: 600_000 }
  )
}

export async function acpDetectAgentLocalVersion(
  agentType: AgentType
): Promise<string | null> {
  return getTransport().call("acp_detect_agent_local_version", { agentType })
}

/**
 * The newest upstream release of an agent that is newer than codeg's pinned
 * version and that Custom install can fetch; `null` when there is none. Hits
 * npm or the ACP registry, so callers ask once per visit, not per render.
 */
export async function acpFetchAgentLatestRelease(
  agentType: AgentType
): Promise<AgentLatestRelease | null> {
  return getTransport().call("acp_fetch_agent_latest_release", { agentType })
}

export async function acpPrepareNpxAgent(
  agentType: AgentType,
  registryVersion: string | null | undefined,
  taskId: string,
  cleanFirst: boolean = false,
  version?: string | null
): Promise<string> {
  return getTransport().call(
    "acp_prepare_npx_agent",
    {
      agentType,
      registryVersion: registryVersion ?? null,
      version: version ?? null,
      cleanFirst,
      taskId,
    },
    { timeoutMs: INSTALL_ANSWER_MS }
  )
}

export async function acpUninstallAgent(
  agentType: AgentType,
  taskId: string
): Promise<void> {
  return getTransport().call(
    "acp_uninstall_agent",
    { agentType, taskId },
    { timeoutMs: INSTALL_ANSWER_MS }
  )
}

/** Whether an agent is offered, and its own env, passed to whatever it runs
 *  on. A masked value keeps the one stored. Returns the number of running
 *  sessions left on stale config by this save (for the settings-side "N
 *  sessions need restart" toast). */
export async function acpUpdateAgentEnv(
  agentType: AgentType,
  params: {
    enabled: boolean
    env: Record<string, string>
  }
): Promise<number> {
  return getTransport().call("acp_update_agent_env", {
    agentType,
    enabled: params.enabled,
    env: params.env,
  })
}

/** Returns the number of running sessions left on stale config by this save
 *  (for the settings-side "N sessions need restart" toast). */
export async function acpUpdateAgentConfig(
  agentType: AgentType,
  params: {
    config_json?: string | null
    system_instructions_content?: string | null
    /** The instructions file the editor showed: the content is written there
     *  (the agent's own file only), not to a fresh resolution. */
    system_instructions_file_path?: string | null
    codex_auth_json?: string | null
    codex_config_toml?: string | null
    /** The config.toml text the draft was loaded from: a key codeg manages
     * (`model_catalog_json`, root `model` while a catalog is published) that
     * differs from it was edited by hand, and the save is refused. */
    codex_config_toml_baseline?: string | null
    /** Compact structured codex model list. The backend publishes what it
     * makes (catalog file, `model_catalog_json`, root `model`) through one
     * commit; callers send config.toml without patching those keys. */
    codex_model_catalog?: string | null
    /** Codex sandbox / approval controls; merged onto the on-disk config.toml
     * server-side. Governs the turns codex starts itself (/goal, /review,
     * /compact) — ordinary turns carry the composer preset's policy instead. */
    codex_sandbox?: CodexSandboxStructuredConfig | null
    grok_config_toml?: string | null
    /** Grok structured controls (mode / reasoning effort); merged onto the
     * on-disk config.toml server-side. */
    grok_structured?: GrokStructuredConfig | null
    /** Raw ~/.cursor/cli-config.json text (advanced editor; whole file). */
    cursor_cli_config_json?: string | null
    /** Cursor structured controls (sandbox / permission rules); merged onto
     * the on-disk cli-config.json server-side. */
    cursor_structured?: CursorStructuredConfig | null
  }
): Promise<number> {
  return getTransport().call("acp_update_agent_config", {
    agentType,
    configJson: params.config_json ?? null,
    systemInstructionsContent: params.system_instructions_content ?? null,
    systemInstructionsFilePath: params.system_instructions_file_path ?? null,
    codexAuthJson: params.codex_auth_json ?? null,
    codexConfigToml: params.codex_config_toml ?? null,
    codexConfigTomlBaseline: params.codex_config_toml_baseline ?? null,
    codexModelCatalog: params.codex_model_catalog ?? null,
    codexSandbox: params.codex_sandbox ?? null,
    grokConfigToml: params.grok_config_toml ?? null,
    grokStructured: params.grok_structured ?? null,
    cursorCliConfigJson: params.cursor_cli_config_json ?? null,
    cursorStructured: params.cursor_structured ?? null,
  })
}

/**
 * Probe `qoder status -o json` for the Qoder auth card. The optional live
 * personal access token lets the probe report on the credential that is on
 * screen rather than a stale saved one.
 */
export async function acpQoderAuthStatus(
  personalAccessToken?: string
): Promise<QoderAuthStatus> {
  return getTransport().call("acp_qoder_auth_status", { personalAccessToken })
}

/**
 * Probe `cursor-agent status --format json` for the Cursor auth card. The
 * optional live API key lets the probe test what's on screen; subscription
 * mode passes an empty string to force (and verify) the browser-login
 * credential.
 */
export async function acpCursorAuthStatus(
  apiKey?: string
): Promise<CursorAuthStatus> {
  return getTransport().call("acp_cursor_auth_status", { apiKey })
}

/** The models of what a new Cursor session would run on, by `cursor-agent
 *  models`. */
export async function acpCursorListModels(): Promise<CursorModelsResult> {
  return getTransport().call("acp_cursor_list_models")
}

/**
 * Persist a Hermes config update. Writes the active provider's API key to
 * ~/.hermes/.env and the model/provider/base_url to ~/.hermes/config.yaml.
 * When `rawConfigYaml` is given, config.yaml is written verbatim (advanced
 * mode), bypassing the structured merge.
 */
export async function acpUpdateHermesConfig(params: {
  provider: string
  apiKey?: string | null
  model?: string | null
  baseUrl?: string | null
  rawConfigYaml?: string | null
}): Promise<void> {
  return getTransport().call("acp_update_hermes_config", {
    provider: params.provider,
    apiKey: params.apiKey ?? null,
    model: params.model ?? null,
    baseUrl: params.baseUrl ?? null,
    rawConfigYaml: params.rawConfigYaml ?? null,
  })
}

/**
 * Persist a Kimi Code config update, keeping exactly one source authoritative.
 * `mode` "apikey" writes the codeg-managed ~/.kimi-code/config.toml provider/model
 * block AND seeds a synthetic gate token so the API key authenticates `kimi acp`
 * (its session gate only checks for a stored token); "login" clears the managed
 * block + removes our synthetic token so a real OAuth login governs; "raw" writes
 * a verbatim config.toml then seeds the gate token. Returns the number of running
 * Kimi sessions left on stale config.
 */
export async function acpUpdateKimiCodeConfig(params: {
  mode: "apikey" | "login" | "raw"
  interfaceType?: string | null
  authType?: string | null
  baseUrl?: string | null
  apiKey?: string | null
  model?: string | null
  maxContextSize?: number | null
  vertexProject?: string | null
  vertexLocation?: string | null
  rawConfigToml?: string | null
  /** Declares a thinking capability on the managed model, which is what makes
   * `kimi acp` advertise its Thinking picker in the composer at all. */
  reasoningEnabled?: boolean | null
  /** Declares `always_thinking` instead of `thinking` — no "Off" row. */
  alwaysThinking?: boolean | null
  /** The reasoning levels the composer offers; passed to the provider verbatim. */
  supportEfforts?: string[] | null
  defaultEffort?: string | null
}): Promise<number> {
  return getTransport().call("acp_update_kimi_code_config", {
    mode: params.mode,
    interfaceType: params.interfaceType ?? null,
    authType: params.authType ?? null,
    baseUrl: params.baseUrl ?? null,
    apiKey: params.apiKey ?? null,
    model: params.model ?? null,
    maxContextSize: params.maxContextSize ?? null,
    vertexProject: params.vertexProject ?? null,
    vertexLocation: params.vertexLocation ?? null,
    rawConfigToml: params.rawConfigToml ?? null,
    reasoningEnabled: params.reasoningEnabled ?? null,
    alwaysThinking: params.alwaysThinking ?? null,
    supportEfforts: params.supportEfforts ?? null,
    defaultEffort: params.defaultEffort ?? null,
  })
}

/**
 * Apply a structured Pi config update. Merge-writes pi's native
 * `~/.pi/agent/settings.json` (`defaultProvider` / `defaultModel` /
 * `defaultThinkingLevel`) and, when an API key is supplied,
 * `~/.pi/agent/auth.json` (`{ "<provider>": { "type": "api_key", "key": ... } }`),
 * preserving every other key in both files.
 */
export async function acpUpdatePiConfig(params: {
  provider: string
  model: string
  thinkingLevel?: string
  apiKey?: string
  /** Custom/self-hosted provider endpoint. When set, `provider` is written to
   * `models.json` (with `customApi` as the wire protocol). Omit for built-ins. */
  customBaseUrl?: string
  customApi?: string
  /** Reasoning declaration for `model` inside the custom provider — pi refuses every
   * thinking level for a model that doesn't declare one. Omit to leave whatever the
   * entry already says untouched (built-in providers carry pi's own declaration). */
  modelReasoning?: {
    reasoning: boolean
    thinkingLevelMap: Record<string, string | null>
  }
  /** The custom provider's whole model list (the chosen model always kept);
   * omit to add the model to whatever the list holds. */
  customModels?: string[]
}): Promise<void> {
  return getTransport().call("acp_update_pi_config", {
    provider: params.provider,
    model: params.model,
    thinkingLevel: params.thinkingLevel ?? null,
    apiKey: params.apiKey ?? null,
    customBaseUrl: params.customBaseUrl ?? null,
    customApi: params.customApi ?? null,
    modelReasoning: params.modelReasoning ?? null,
    customModels: params.customModels ?? null,
  })
}

/**
 * Read pi's current native config for the settings panel: the three
 * `settings.json` model keys plus the provider names present in `auth.json`
 * (sorted). Missing files surface as `null` / an empty list.
 */
export async function loadPiConfig(): Promise<{
  defaultProvider: string | null
  defaultModel: string | null
  defaultThinkingLevel: string | null
  authProviders: string[]
  /** Custom/self-hosted providers defined in `models.json`, sorted by id. Used
   * to rehydrate the custom-provider form and detect a custom `defaultProvider`. */
  customProviders: {
    id: string
    baseUrl: string
    api: string
    /** Models the provider defines, sorted by id. `reasoning: null` means the
     * entry never declared one — distinct from an explicit `false`. */
    models: {
      id: string
      reasoning: boolean | null
      thinkingLevelMap: Record<string, string | null>
    }[]
  }[]
}> {
  return getTransport().call("acp_load_pi_config", {})
}

/** One built-in model's thinking capability, as pi's own registry reports it. */
export interface PiModelCapability {
  provider: string
  id: string
  reasoning: boolean
  thinkingLevelMap: Record<string, string | null>
}

/**
 * Whether pi answered the catalog query, and if not, why — `models` is empty
 * unless this is `ok`. An `ok` list covers only providers pi has credentials for.
 */
export type PiCatalogStatus =
  | "ok"
  | "not_found"
  | "relative_path"
  | "failed"
  | "timed_out"

export interface PiModelCatalog {
  status: PiCatalogStatus
  models: PiModelCapability[]
}

/**
 * pi's built-in model catalog, asked of the configured pi runtime (offline — no
 * session, no prompt, no network).
 */
export async function listPiModelCapabilities(): Promise<PiModelCatalog> {
  return getTransport().call("acp_list_pi_model_capabilities", {})
}

/**
 * Read the DeepSeek Harness model catalog — `llm-deepseek.models` in
 * `$DSH_HOME/settings.yaml` — for the settings panel. A missing document is
 * "inheriting the agent's built-in list", not an error; an unreadable one
 * arrives as `error` so the panel can refuse to edit it.
 */
export async function loadDeepSeekModelCatalog(
  version?: string | null
): Promise<DeepSeekModelCatalog> {
  return getTransport().call("acp_load_deepseek_model_catalog", {
    version: version ?? null,
  })
}

/**
 * Store the DeepSeek Harness model catalog, replacing `llm-deepseek.models`
 * and leaving every other key (and every comment) in the document alone.
 *
 * `null` — and an empty list — REMOVE the key, so the agent's built-in catalog
 * is inherited again. Invalid entries are rejected before anything is written.
 * The agent reads the document at launch, so a save reaches sessions started
 * after it, not the ones already running.
 */
export async function updateDeepSeekModelCatalog(
  models: DeepSeekCatalogModel[] | null,
  version?: string | null
): Promise<void> {
  return getTransport().call("acp_update_deepseek_model_catalog", {
    models,
    version: version ?? null,
  })
}

/**
 * Read the DeepSeek Harness provider routes — `llm-pi-ai.providers` in the
 * bridge's own `$DSH_HOME/deepseek-acp/settings.yaml`. While that document does
 * not exist the routes come from the legacy harness documents the bridge
 * imports, and `source` says which one.
 */
export async function loadDeepSeekProviderRoutes(): Promise<DeepSeekProviderRoutes> {
  return getTransport().call("acp_load_deepseek_provider_routes", {})
}

/**
 * Store the DeepSeek Harness provider routes, replacing `llm-pi-ai.providers`
 * in the bridge's own document and leaving every other key (and every other
 * section) alone. `null` — and an empty list — REMOVE the routes, so only the
 * official DeepSeek route remains.
 */
export async function updateDeepSeekProviderRoutes(
  routes: DeepSeekProviderRoute[] | null
): Promise<void> {
  return getTransport().call("acp_update_deepseek_provider_routes", { routes })
}

/**
 * Step one of a browser-free Antigravity sign-in. Mirrors
 * `AntigravityLoginStart` in src-tauri/src/acp/antigravity_login.rs.
 * `agy acp --login` always asks for consent, so there is always a link.
 */
export type AntigravityLoginStart = {
  /** Opaque id for this attempt; pass it back to finish/cancel. */
  handle: string
  /** The Google consent URL — open it in any browser, on any machine. */
  authUrl: string
  /**
   * Where the browser lands after consent. The CLI asks the user to paste
   * that address (or the code) back, so the panel shows it as the expected
   * next step.
   */
  redirectUri: string
  methodId: string
  /** codeg ends the waiting sign-in after this many seconds. */
  expiresInSecs: number
}

/** Step two's answer. Mirrors `AntigravityLoginOutcome` in the same file. */
export type AntigravityLoginOutcome = {
  signedIn: boolean
  /** The agent's own words when it refused; `null` on success. */
  message: string | null
  /**
   * Whether the same link still works. True only when codeg rejected the paste
   * itself — the CLI never saw it, so the consent already given is still good
   * and only the paste needs fixing. False once the code went out:
   * `agy acp --login` consumes it and exits.
   */
  retryable: boolean
}

/**
 * Begin signing in to Antigravity on a machine with no browser.
 *
 * `agy acp --login` prints a Google consent URL and waits on stdin for the
 * authorization code. The backend spawns that child, scrapes the link, and
 * hands it back so the consent can happen in whatever browser the user has.
 */
export async function acpAntigravityLoginStart(
  methodId: string
): Promise<AntigravityLoginStart> {
  // The backend spawns `agy acp --login` and waits up to 20s for the printed
  // link. The remote-desktop proxy's 30s default leaves little margin on a
  // loaded machine, so the ceiling clears the backend's own generously.
  return getTransport().call(
    "acp_antigravity_login_start",
    { methodId },
    { timeoutMs: 180_000 }
  )
}

/**
 * Finish that sign-in with the authorization code (or the full address the
 * browser landed on). The backend writes it to the `agy acp --login` child's
 * stdin and waits for the CLI to exchange it and store the credential.
 */
export async function acpAntigravityLoginFinish(
  handle: string,
  redirect: string
): Promise<AntigravityLoginOutcome> {
  // Up to 180s for the CLI's token exchange. Timing out under that would be the
  // worst case available: the attempt is already spent, so the sign-in cannot
  // be retried, and its result would be lost with it.
  return getTransport().call(
    "acp_antigravity_login_finish",
    { handle, redirect },
    { timeoutMs: 240_000 }
  )
}

/** Abandon a pending browser-free sign-in and stop its agent process. */
export async function acpAntigravityLoginCancel(handle: string): Promise<void> {
  return getTransport().call("acp_antigravity_login_cancel", { handle })
}

/**
 * Clear the credential Antigravity is holding (through the CLI's ACP
 * `logout`), so the next sign-in can reach a different Google account.
 * Running Antigravity sessions end first, since they would write it back.
 */
export async function acpAntigravitySignOut(): Promise<void> {
  // The backend spawns `agy acp` and puts two requests to it, 30s each, after
  // ending any sign-in still exchanging a code. The transport defaults — 60s
  // on web, 30s through the remote-desktop proxy — could abort mid-way.
  return getTransport().call(
    "acp_antigravity_sign_out",
    {},
    { timeoutMs: 180_000 }
  )
}

/**
 * Trust `path` for Cursor, which refuses to open a session in a folder it does
 * not trust (`cursor_workspace_trust_required`): writes the marker Cursor's own
 * interactive trust prompt writes. Pass the folder exactly as Cursor named it.
 * Call it from an explicit user action only — trusting lets Cursor load the
 * folder's own `.cursor` configuration, and the standalone `cursor-agent`
 * honours it too. Resolves with the path now trusted.
 */
export async function acpCursorTrustWorkspace(path: string): Promise<string> {
  return getTransport().call("acp_cursor_trust_workspace", { path })
}

/**
 * Launch Hermes's interactive setup in the OS terminal (desktop only). `kind`
 * picks the flow; the backend constructs the exact command from the registry
 * recipe (no arbitrary shell text crosses the boundary).
 */
export async function acpOpenHermesSetupTerminal(
  kind: "setup" | "model"
): Promise<void> {
  return getTransport().call("acp_open_hermes_setup_terminal", { kind })
}

/** Ensure ~/.hermes exists and reveal it in the system file manager (desktop). */
export async function acpRevealHermesHome(): Promise<void> {
  return getTransport().call("acp_reveal_hermes_home", {})
}

export async function acpReorderAgents(agentTypes: AgentType[]): Promise<void> {
  return getTransport().call("acp_reorder_agents", { agentTypes })
}

// ---------------------------------------------------------------------------
// Custom ACP agents — agents the user registers from ACP registry information
// instead of ones codeg ships hand-written support for.
// ---------------------------------------------------------------------------

/** One platform's binary release inside a custom agent's distribution spec. */
export interface CustomAgentBinarySpec {
  archive: string
  cmd?: string
  args?: string[]
  env?: Record<string, string>
  sha256?: string
}

export interface CustomAgentPackageSpec {
  package: string
  args?: string[]
  env?: Record<string, string>
  /** Console-script name the package installs; derived when omitted. */
  cmd?: string
  nodeRequired?: string
  uvRequired?: string
  python?: string
}

/**
 * A custom agent's launch spec — byte-for-byte the ACP registry's
 * `distribution` object, so a registry entry can be pasted verbatim.
 */
export interface CustomAgentSpec {
  npx?: CustomAgentPackageSpec
  uvx?: CustomAgentPackageSpec
  binary?: Record<string, CustomAgentBinarySpec>
}

export type CustomDistributionKind = "npx" | "uvx" | "binary"

export interface CustomAgentInfo {
  registryId: string
  /** `custom:<registryId>` — pass this wherever an `AgentType` is expected. */
  agentType: AgentType
  name: string
  description: string
  version: string
  distributionKind: string
  spec: CustomAgentSpec
  iconUrl: string | null
  /**
   * User declaration that the agent reads the shared `.agents/skills` store;
   * with `skillsDir`, gates the skills matrices.
   */
  skillsSharedStore: boolean
  /** The agent's own skills directory (absolute), when declared. */
  skillsDir: string | null
  /**
   * "registry" | "manual". Every whole-definition re-save must send it back,
   * or the definition's provenance would reset.
   */
  source: string
  /** Optional command that prints the locally installed version. */
  versionProbe: string | null
  /**
   * User declaration that the agent accepts MCP servers on the ACP wire —
   * for a custom agent, codeg's built-in codeg-mcp companion. Off means the
   * connection is made without it, for agents that fail `session/new` when
   * any server is sent.
   */
  supportsMcp: boolean
  /**
   * The optional ACP client capabilities the user turned on or off, by their
   * path under `clientCapabilities`. One that is missing is automatic: codeg
   * decides by the CLI the agent runs.
   */
  clientCapabilities: Record<string, boolean>
  /** What automatic does for this agent, for every capability there is. */
  clientCapabilityDefaults: Record<string, boolean>
  /** False when the definition cannot launch here (e.g. no build for this OS). */
  launchable: boolean
  problem: string | null
}

/** One entry of the public ACP registry, annotated for the picker. */
export interface RegistryCatalogAgent {
  registryId: string
  name: string
  description: string
  version: string | null
  iconUrl: string | null
  website: string | null
  repository: string | null
  license: string | null
  distributionKinds: string[]
  /** codeg already ships hand-written support for this agent. */
  builtin: boolean
  /** Already registered as a custom agent. */
  installed: boolean
  supportedOnPlatform: boolean
  spec: CustomAgentSpec
}

export async function acpListCustomAgents(): Promise<CustomAgentInfo[]> {
  return getTransport().call("acp_list_custom_agents", {})
}

export async function acpSaveCustomAgent(params: {
  registryId: string
  name: string
  description?: string
  version?: string
  distributionKind: CustomDistributionKind
  spec: CustomAgentSpec
  iconUrl?: string | null
  skillsSharedStore?: boolean
  skillsDir?: string | null
  /**
   * "registry" | "manual". Omitted = the backend keeps the stored row's
   * provenance (or "manual" for a new row).
   */
  source?: string
  /** Optional version-probe command; full-replace like the skills fields. */
  versionProbe?: string | null
  /**
   * MCP declaration. Omitted = the backend keeps the stored row's value (or
   * on, for a new row) — the safe default here is what is already stored.
   */
  supportsMcp?: boolean
  /**
   * Client capabilities, the whole map: one left out of it is automatic.
   * Without the map the stored ones are kept.
   */
  clientCapabilities?: Record<string, boolean>
}): Promise<void> {
  return getTransport().call("acp_save_custom_agent", { params })
}

/**
 * Change ONE declaration on a stored custom-agent definition.
 *
 * `acp_save_custom_agent` is a full replace: a declaration the payload leaves
 * out is cleared, not kept — so a caller that edits one field has to send every
 * other field back. That makes the payload only as fresh as whatever the caller
 * is holding, and the settings page renders several independent cards over the
 * SAME definition, each loaded once on mount. Sending a card's own snapshot
 * therefore lets it revert a save another card made after it mounted (turn MCP
 * off in one card, flip a skills switch in the other, and MCP comes back on).
 *
 * So the definition is re-read here, immediately before the write, and the
 * patch is applied to THAT. Callers pass only what they are actually changing,
 * and a stale card cannot resurrect a value it never showed. The remaining
 * window is read-to-write, which is as narrow as this gets without a
 * compare-and-swap on the backend.
 */
export async function acpPatchCustomAgent(
  registryId: string,
  patch: Partial<
    Pick<
      CustomAgentInfo,
      "skillsSharedStore" | "skillsDir" | "supportsMcp" | "versionProbe"
    >
  > & {
    /** Only the ones that change; null goes back to automatic. */
    clientCapabilities?: Record<string, boolean | null>
  }
): Promise<void> {
  const current = (await acpListCustomAgents()).find(
    (a) => a.registryId === registryId
  )
  if (!current) {
    // Deleted from another window while this card was open. Failing is right:
    // saving would re-create the definition the user just removed.
    throw new Error(`Custom agent ${registryId} no longer exists`)
  }
  const { clientCapabilities, ...rest } = patch
  return acpSaveCustomAgent({
    registryId: current.registryId,
    name: current.name,
    description: current.description,
    version: current.version,
    distributionKind: current.distributionKind as CustomDistributionKind,
    spec: current.spec,
    iconUrl: current.iconUrl,
    source: current.source,
    skillsSharedStore: current.skillsSharedStore,
    skillsDir: current.skillsDir,
    supportsMcp: current.supportsMcp,
    clientCapabilities: withClientCapabilities(
      current.clientCapabilities,
      clientCapabilities
    ),
    versionProbe: current.versionProbe,
    ...rest,
  })
}

/** `stored` with `changes` made to it; null takes a declaration out. */
export function withClientCapabilities(
  stored: Record<string, boolean>,
  changes: Record<string, boolean | null> = {}
): Record<string, boolean> {
  return Object.fromEntries(
    Object.entries({ ...stored, ...changes }).filter(
      (entry): entry is [string, boolean] => entry[1] !== null
    )
  )
}

export async function acpDeleteCustomAgent(
  registryId: string,
  deleteTranscripts: boolean
): Promise<void> {
  return getTransport().call("acp_delete_custom_agent", {
    registryId,
    deleteTranscripts,
  })
}

/** Fetch the public ACP registry (network). */
export async function acpFetchRegistryCatalog(): Promise<
  RegistryCatalogAgent[]
> {
  return getTransport().call("acp_fetch_registry_catalog", {})
}

export async function acpAddRegistryAgent(
  registryId: string,
  distributionKind?: CustomDistributionKind
): Promise<void> {
  return getTransport().call("acp_add_registry_agent", {
    registryId,
    distributionKind,
  })
}

/**
 * The platform key (`darwin-aarch64`, …) binary distributions are keyed by on
 * the machine that runs installs — the server in server mode, hence a backend
 * question rather than a userAgent sniff.
 */
export async function acpCurrentPlatform(): Promise<string> {
  return getTransport().call("acp_current_platform", {})
}

export async function acpPreflight(
  agentType: AgentType,
  forceRefresh?: boolean
): Promise<PreflightResult> {
  return getTransport().call("acp_preflight", {
    agentType,
    forceRefresh: forceRefresh ?? null,
  })
}

export async function opencodeListPlugins(): Promise<OpencodePluginList> {
  return getTransport().call("opencode_list_plugins", {})
}

export async function opencodeProviderCatalog(
  forceRefresh?: boolean
): Promise<OpenCodeCatalogProvider[]> {
  return getTransport().call("opencode_provider_catalog", {
    forceRefresh: forceRefresh ?? null,
  })
}

/** The official codex model catalog (full ModelInfo entries), sourced at runtime
 *  from the codex codeg actually launches (cache + bundled fallback). Used for
 *  the official list, "quick-add official", and as the clone template for custom
 *  entries. Pass `forceRefresh` to bypass the cache and re-run codex. */
export async function codexBundledCatalog(
  forceRefresh?: boolean
): Promise<CodexModelInfo[]> {
  return getTransport().call("codex_bundled_catalog", {
    forceRefresh: forceRefresh ?? null,
  })
}

/** How long a call may take that starts OpenCode to ask it: a busy computer
 *  takes a minute to load its plugins, and OpenCode's own word for that comes
 *  only then (`acp/opencode_credentials.rs`). */
const OPENCODE_HELPER_MS = 100_000

/** Every integration OpenCode 2 knows (providers, mostly), with how each is
 *  connected. Asked of OpenCode itself, with the environment a session would
 *  launch it with; never carries a secret. Needs OpenCode 2 installed. */
export async function opencodeListIntegrations(): Promise<
  OpenCodeIntegration[]
> {
  return getTransport().call(
    "opencode_list_integrations",
    {},
    { timeoutMs: OPENCODE_HELPER_MS }
  )
}

/** Store an API key for an OpenCode integration in OpenCode's own credential
 *  store. Returns the integrations as that leaves them, and how many running
 *  OpenCode sessions need a restart to use it. */
export async function opencodeConnectKey(
  request: OpenCodeConnectKeyRequest
): Promise<OpenCodeCredentialChange> {
  return getTransport().call(
    "opencode_connect_key",
    { request },
    { timeoutMs: OPENCODE_HELPER_MS }
  )
}

/** Remove every credential OpenCode stores for an integration. */
export async function opencodeDisconnectProvider(
  integrationId: string
): Promise<OpenCodeCredentialChange> {
  return getTransport().call(
    "opencode_disconnect_provider",
    { integrationId },
    { timeoutMs: OPENCODE_HELPER_MS }
  )
}

/** Fetch a provider's model list for the settings page, without publishing
 *  it (the next save does). A native catalog is checked by the codex that
 *  would run; the answer is cached for that save. */
export async function codexFetchEndpointCatalog(
  params: CodexCatalogRequest
): Promise<CodexEndpointCatalogView> {
  return getTransport().call("codex_fetch_endpoint_catalog", { params })
}

/** What saving this Codex draft would make of the keys codeg manages. Never
 *  fetches, checks or writes. */
export async function codexCatalogPlanPreview(params: {
  configToml: string
  authJson?: string | null
  modelList?: string | null
}): Promise<CodexPlanPreview> {
  return getTransport().call("codex_catalog_plan_preview", { params })
}

/** The published provider list, when it answers this request. */
export async function codexEndpointCatalogPublished(
  params: CodexCatalogRequest
): Promise<CodexCatalogLookup> {
  return getTransport().call("codex_endpoint_catalog_published", { params })
}

/** The cached answer to exactly this request. Never fetches. */
export async function codexEndpointCatalogCached(
  params: CodexCatalogRequest
): Promise<CodexCatalogLookup> {
  return getTransport().call("codex_endpoint_catalog_cached", { params })
}

/** What is published for a connection (absent: Codex's own settings), and how
 *  refreshing it goes. */
export async function codexEndpointCatalogStatus(
  source?: AgentInstanceId
): Promise<CodexCatalogStatus> {
  return getTransport().call("codex_endpoint_catalog_status", {
    source: source ?? null,
  })
}

/** "Refresh now": fetch the provider list whatever its age and publish what
 *  the current settings make of it. */
export async function codexRefreshEndpointCatalog(
  source?: AgentInstanceId
): Promise<CodexCatalogStatus> {
  return getTransport().call("codex_refresh_endpoint_catalog", {
    source: source ?? null,
  })
}

/** Declare `spec` in OpenCode's `plugins`; OpenCode installs a package plugin
 *  itself the next time a session starts. */
export async function opencodeAddPlugin(
  spec: string
): Promise<OpencodePluginList> {
  return getTransport().call("opencode_add_plugin", { spec })
}

/** Remove every declaration of `spec` from OpenCode's plugin lists. */
export async function opencodeRemovePlugin(
  spec: string
): Promise<OpencodePluginList> {
  return getTransport().call("opencode_remove_plugin", { spec })
}

export async function acpListAgentSkills(params: {
  agentType: AgentType
  workspacePath?: string | null
  /** Also list the dangling links under a skill's name (owner `broken`), so
   *  they can be repaired or removed. Only the Harness page asks: an older
   *  backend ignores it. */
  includeBroken?: boolean
}): Promise<AgentSkillsListResult> {
  return getTransport().call("acp_list_agent_skills", {
    agentType: params.agentType,
    workspacePath: params.workspacePath ?? null,
    ...(params.includeBroken ? { includeBroken: true } : {}),
  })
}

/**
 * The skills an agent's sessions can load, for the composer menus. For
 * OpenCode that is every skill it reads (`.claude` folders and the folders
 * above the workspace included), more than the Skills settings page manages
 * through {@link acpListAgentSkills}; for every other agent the two agree.
 */
export async function acpListAgentRuntimeSkills(params: {
  agentType: AgentType
  workspacePath?: string | null
}): Promise<AgentSkillsListResult> {
  return getTransport().call("acp_list_agent_runtime_skills", {
    agentType: params.agentType,
    workspacePath: params.workspacePath ?? null,
  })
}

export async function acpReadAgentSkill(params: {
  agentType: AgentType
  scope: AgentSkillScope
  skillId: string
  workspacePath?: string | null
}): Promise<AgentSkillContent> {
  return getTransport().call("acp_read_agent_skill", {
    agentType: params.agentType,
    scope: params.scope,
    skillId: params.skillId,
    workspacePath: params.workspacePath ?? null,
  })
}

export async function acpSaveAgentSkill(params: {
  agentType: AgentType
  scope: AgentSkillScope
  skillId: string
  content: string
  workspacePath?: string | null
  layout?: AgentSkillLayout | null
  /**
   * A new skill: refused (`id_taken`) when the id is already used in any
   * directory of the scope or in Codeg's store. Without it an existing skill
   * of that id is updated.
   */
  create?: boolean
}): Promise<AgentSkillItem> {
  return getTransport().call("acp_save_agent_skill", {
    agentType: params.agentType,
    scope: params.scope,
    skillId: params.skillId,
    content: params.content,
    workspacePath: params.workspacePath ?? null,
    layout: params.layout ?? null,
    ...(params.create ? { create: true } : {}),
  })
}

export async function acpDeleteAgentSkill(params: {
  agentType: AgentType
  scope: AgentSkillScope
  skillId: string
  workspacePath?: string | null
}): Promise<void> {
  return getTransport().call("acp_delete_agent_skill", {
    agentType: params.agentType,
    scope: params.scope,
    skillId: params.skillId,
    workspacePath: params.workspacePath ?? null,
  })
}

// ─── Experts (built-in expert skills) ───────────────────────────────────

export async function expertsList(): Promise<ExpertListItem[]> {
  return getTransport().call("experts_list")
}

/** One round-trip snapshot of every (expert, agent) link state for the matrix. */
export async function expertsListAllInstallStatuses(): Promise<
  ExpertInstallStatus[]
> {
  return getTransport().call("experts_list_all_install_statuses")
}

/** Apply a batch of enable/disable ops; returns one result per op. */
export async function expertsApplyLinks(
  ops: LinkOp[]
): Promise<LinkOpResult[]> {
  return getTransport().call("experts_apply_links", { ops })
}

export async function expertsReadContent(expertId: string): Promise<string> {
  return getTransport().call("experts_read_content", { expertId })
}

export async function expertsOpenCentralDir(): Promise<string> {
  return getTransport().call("experts_open_central_dir")
}

// ─── Science (built-in scientific-research skills) ──────────────────────
// Link statuses reuse the Expert* DTOs (like office tools do): the
// `expertId` field carries the science skill id.

export async function scienceList(): Promise<ScienceListItem[]> {
  return getTransport().call("science_list")
}

/** One round-trip snapshot of every (science skill, agent) link state. */
export async function scienceListAllInstallStatuses(): Promise<
  ExpertInstallStatus[]
> {
  return getTransport().call("science_list_all_install_statuses")
}

/** Apply a batch of enable/disable ops; returns one result per op. */
export async function scienceApplyLinks(
  ops: LinkOp[]
): Promise<LinkOpResult[]> {
  return getTransport().call("science_apply_links", { ops })
}

export async function scienceReadContent(skillId: string): Promise<string> {
  return getTransport().call("science_read_content", { skillId })
}

// ─── Custom (user-authored) skills ──────────────────────────────────────
// The fourth skill pack: user-created skills in the same central store, told
// apart from the built-in packs by exclusion. Link statuses reuse the Expert*
// DTOs (`expertId` carries the custom skill id).

export async function customList(): Promise<CustomSkillItem[]> {
  return getTransport().call("custom_list")
}

/** One round-trip snapshot of every (custom skill, agent) link state. */
export async function customListAllInstallStatuses(): Promise<
  ExpertInstallStatus[]
> {
  return getTransport().call("custom_list_all_install_statuses")
}

/** Apply a batch of enable/disable ops; returns one result per op. */
export async function customApplyLinks(ops: LinkOp[]): Promise<LinkOpResult[]> {
  return getTransport().call("custom_apply_links", { ops })
}

export async function customReadSkill(id: string): Promise<string> {
  return getTransport().call("custom_read_skill", { id })
}

export async function customCreateSkill(params: {
  id: string
  content: string
}): Promise<CustomSkillItem> {
  return getTransport().call("custom_create_skill", {
    id: params.id,
    content: params.content,
  })
}

export async function customSaveSkill(params: {
  id: string
  content: string
}): Promise<CustomSkillItem> {
  return getTransport().call("custom_save_skill", {
    id: params.id,
    content: params.content,
  })
}

export async function customDuplicateSkill(params: {
  sourceId: string
  newId: string
}): Promise<CustomSkillItem> {
  return getTransport().call("custom_duplicate_skill", {
    sourceId: params.sourceId,
    newId: params.newId,
  })
}

export async function customImportSkill(params: {
  sourcePath: string
  id?: string | null
}): Promise<CustomSkillItem> {
  return getTransport().call("custom_import_skill", {
    sourcePath: params.sourcePath,
    id: params.id ?? null,
  })
}

/**
 * Import an agent's own (global-scope) skills into the shared central store so
 * they can be re-enabled for any agent. Returns one result per id; skills
 * already in the store are reported as `skipped`, not errors.
 */
export async function customImportFromAgent(params: {
  agentType: AgentType
  ids: string[]
}): Promise<CustomImportResult[]> {
  return getTransport().call("custom_import_from_agent", {
    agentType: params.agentType,
    ids: params.ids,
  })
}

/** Batch-delete custom skills (cleans up their agent links first). */
export async function customDeleteSkills(
  ids: string[]
): Promise<CustomDeleteResult[]> {
  return getTransport().call("custom_delete_skills", { ids })
}

// ─── Office tools ───

export async function officecliDetect(): Promise<OfficecliInfo> {
  return getTransport().call("officecli_detect")
}

export async function officecliInstall(taskId: string): Promise<OfficecliInfo> {
  // The vendor installer downloads + extracts a multi-MB binary; allow well
  // beyond the default 60s web-call timeout so slow networks don't surface a
  // spurious timeout while progress is still streaming. Sits 30s ABOVE the
  // backend's own 600s deadline so the backend's structured timeout error wins
  // the race instead of a generic transport abort. `taskId` correlates the
  // `app://officecli-install` stream the settings page subscribes to.
  return getTransport().call(
    "officecli_install",
    { taskId },
    { timeoutMs: 630_000 }
  )
}

export async function officecliUninstall(): Promise<OfficecliInfo> {
  return getTransport().call("officecli_uninstall")
}

export async function officecliListSkills(): Promise<OfficecliSkill[]> {
  return getTransport().call("officecli_list_skills")
}

export async function officecliSyncSkills(): Promise<SkillSyncReport> {
  return getTransport().call("officecli_sync_skills")
}

/** One round-trip snapshot of every (skill, agent) link state for the matrix. */
export async function officecliSkillListAllInstallStatuses(): Promise<
  ExpertInstallStatus[]
> {
  return getTransport().call("officecli_skill_list_all_install_statuses")
}

/** Apply a batch of enable/disable ops; returns one result per op. */
export async function officecliSkillApplyLinks(
  ops: LinkOp[]
): Promise<LinkOpResult[]> {
  return getTransport().call("officecli_skill_apply_links", { ops })
}

export async function officecliSkillReadContent(
  skillId: string
): Promise<string> {
  return getTransport().call("officecli_skill_read_content", { skillId })
}

/**
 * Render an office file (.docx/.xlsx/.pptx) to self-contained HTML via the
 * OfficeCLI backend, for the in-app preview. `path` is relative to `rootPath`.
 */
export async function officecliRenderHtml(
  rootPath: string,
  path: string
): Promise<string> {
  return getTransport().call("officecli_render_html", { rootPath, path })
}

/**
 * Start (or share, by ref-count) a long-lived `officecli watch` preview server
 * for an office file and return its loopback `port` plus a per-watch `cap`
 * capability. `path` is relative to `rootPath`. Live refresh is driven by
 * officecli's own SSE channel, so the preview no longer re-reads (and locks)
 * the file the way the one-shot {@link officecliRenderHtml} did.
 *
 * `cap` names this watch: a new one mints a new `cap`. Web/server mode also
 * authenticates the iframe with it, loading the preview through the
 * `/api/office-watch-proxy/{port}` reverse proxy with `?cap=` (the master
 * token never enters the iframe); desktop loads the loopback port directly.
 *
 * `hold` (web/server mode only) names the hold this start took on the watch,
 * which the page renews and releases by name.
 */
export async function startOfficeWatch(
  rootPath: string,
  path: string
): Promise<{ port: number; cap: string; hold?: string }> {
  // Allow the backend's 120s cold-start budget plus cleanup/response overhead.
  return getTransport().call(
    "start_office_watch",
    { rootPath, path },
    { timeoutMs: 150_000 }
  )
}

/**
 * Release one reference to an office file's watch preview server. `cap` and
 * `hold` are what {@link startOfficeWatch} returned: when that watch is gone
 * (stopped with its folder, say) the release is a no-op instead of taking a
 * reference from whatever watch serves the file now, and a web page's release
 * takes only its own hold.
 */
export async function stopOfficeWatch(
  rootPath: string,
  path: string,
  cap?: string,
  hold?: string
): Promise<void> {
  return getTransport().call("stop_office_watch", {
    rootPath,
    path,
    cap,
    hold,
  })
}

/**
 * Renew this window's hold on the watch named by `cap`, and say whether it is
 * still the live one serving the file — false once it was stopped, crashed,
 * or replaced by a new one. A web page's hold lapses when the page goes quiet
 * (the server can't tell a closed browser from one that just isn't talking),
 * so a preview renews on a timer, naming its `hold`; one that lapsed meanwhile
 * comes back. A desktop window's never lapses, and for it this only asks.
 */
export async function renewOfficeWatch(
  rootPath: string,
  path: string,
  cap: string,
  hold?: string
): Promise<boolean> {
  return getTransport().call("renew_office_watch", {
    rootPath,
    path,
    cap,
    hold,
  })
}

export async function getSystemProxySettings(): Promise<SystemProxySettings> {
  return getTransport().call("get_system_proxy_settings")
}

export async function updateSystemProxySettings(
  settings: SystemProxySettings
): Promise<SystemProxySettings> {
  return getTransport().call("update_system_proxy_settings", { settings })
}

export async function getSystemLanguageSettings(): Promise<SystemLanguageSettings> {
  return getTransport().call("get_system_language_settings")
}

export async function updateSystemLanguageSettings(
  settings: SystemLanguageSettings
): Promise<SystemLanguageSettings> {
  return getTransport().call("update_system_language_settings", { settings })
}

export async function getSystemTerminalSettings(): Promise<SystemTerminalSettings> {
  return getTransport().call("get_system_terminal_settings")
}

export async function updateSystemTerminalSettings(
  settings: SystemTerminalSettings
): Promise<SystemTerminalSettings> {
  return getTransport().call("update_system_terminal_settings", { settings })
}

export async function getAvailableTerminalShells(): Promise<AvailableTerminalShells> {
  return getTransport().call("get_available_terminal_shells")
}

export async function probeTerminalShellPath(path: string): Promise<boolean> {
  return getTransport().call("probe_terminal_shell_path", { path })
}

export async function getSystemRenderingSettings(): Promise<SystemRenderingSettings> {
  return getTransport().call("get_system_rendering_settings")
}

export async function updateSystemRenderingSettings(
  settings: SystemRenderingSettings
): Promise<SystemRenderingSettings> {
  return getTransport().call("update_system_rendering_settings", { settings })
}

export async function getSystemAutostartSettings(): Promise<SystemAutostartSettings> {
  return getTransport().call("get_system_autostart_settings")
}

export async function updateSystemAutostartSettings(
  settings: SystemAutostartSettings
): Promise<SystemAutostartSettings> {
  return getTransport().call("update_system_autostart_settings", { settings })
}

// --- Close window behavior ---

/**
 * Emitted when a close press needs an answer. Addressed to `main`, but the
 * Tauri transport subscribes with `EventTarget::Any`, so every webview sharing
 * the root layout still receives it — `CloseRequestDialog` gates on the window
 * label rather than trusting the target.
 */
export const CLOSE_REQUEST_EVENT = "app://close-request"

export async function getSystemCloseBehaviorSettings(): Promise<SystemCloseBehaviorSettingsView> {
  return getTransport().call("get_system_close_behavior_settings")
}

export async function updateSystemCloseBehaviorSettings(
  behavior: CloseWindowBehavior
): Promise<SystemCloseBehaviorSettingsView> {
  return getTransport().call("update_system_close_behavior_settings", {
    behavior,
  })
}

/** Whether conversations Codeg's end cut off go on by themselves at its next
 *  start. */
export async function getContinueAfterRestart(): Promise<boolean> {
  return getTransport().call("get_continue_after_restart")
}

export async function setContinueAfterRestart(enabled: boolean): Promise<void> {
  return getTransport().call("set_continue_after_restart", { enabled })
}

/**
 * Answer an open close prompt. The backend holds a "a prompt is up" flag that
 * only this call clears, so every dismissal path — including Cancel and the
 * Esc key — has to reach it or the close button goes dead for the session.
 */
export async function resolveCloseRequest(
  action: "minimize" | "exit" | "cancel",
  remember: boolean
): Promise<void> {
  return getTransport().call("resolve_close_request", { action, remember })
}

export async function listenCloseRequest(
  handler: (payload: CloseRequestPayload) => void
): Promise<() => void> {
  return getTransport().subscribe<CloseRequestPayload>(
    CLOSE_REQUEST_EVENT,
    handler
  )
}

// --- Logging ---

/** Live-tail channel: one event per appended log record. */
export const LOG_APPENDED_EVENT = "logs://appended"
/** Cross-window broadcast announcing a log-level change. */
export const LOG_SETTINGS_CHANGED_EVENT = "log-settings://changed"

export async function getLogSettings(): Promise<LogSettingsView> {
  return getTransport().call("get_log_settings")
}

export async function setLogSettings(
  settings: LogSettings
): Promise<LogSettings> {
  return getTransport().call("set_log_settings", { settings })
}

export async function getRecentLogs(params: {
  limit: number
  minLevel?: string
  search?: string
}): Promise<LogRecord[]> {
  return getTransport().call("get_recent_logs", {
    limit: params.limit,
    minLevel: params.minLevel,
    search: params.search,
  })
}

export async function listLogFiles(): Promise<LogFileInfo[]> {
  return getTransport().call("list_log_files")
}

/** Ensure the logs dir exists and return its absolute path (desktop only). */
export async function openLogsDir(): Promise<string> {
  return getTransport().call("open_logs_dir")
}

/** Read a single on-disk log file (web download / paginate). Returns the
 * newest `maxBytes` when capped. */
export async function readLogFile(
  name: string,
  maxBytes?: number
): Promise<string> {
  return getTransport().call("read_log_file", { name, maxBytes })
}

export async function subscribeLogAppended(
  handler: (record: LogRecord) => void
): Promise<() => void> {
  return getTransport().subscribe<LogRecord>(LOG_APPENDED_EVENT, handler)
}

export async function subscribeLogSettingsChanged(
  handler: (settings: LogSettings) => void
): Promise<() => void> {
  return getTransport().subscribe<LogSettings>(
    LOG_SETTINGS_CHANGED_EVENT,
    handler
  )
}

// --- Version Control ---

export async function detectGit(): Promise<GitDetectResult> {
  return getTransport().call("detect_git")
}

export async function testGitPath(path: string): Promise<GitDetectResult> {
  return getTransport().call("test_git_path", { path })
}

export async function getGitSettings(): Promise<GitSettings> {
  return getTransport().call("get_git_settings")
}

export async function updateGitSettings(
  settings: GitSettings
): Promise<GitSettings> {
  return getTransport().call("update_git_settings", { settings })
}

export async function getGitHubAccounts(): Promise<GitHubAccountsSettings> {
  return getTransport().call("get_github_accounts")
}

export async function validateGitHubToken(
  serverUrl: string,
  token: string
): Promise<GitHubTokenValidation> {
  return getTransport().call("validate_github_token", { serverUrl, token })
}

/** Same answer shape as GitHub's, from `GET /api/v4/user` (+ the token's own
 *  scopes, which GitLab reports on a separate endpoint). */
export async function validateGitLabToken(
  serverUrl: string,
  token: string
): Promise<GitHubTokenValidation> {
  return getTransport().call("validate_gitlab_token", { serverUrl, token })
}

/** Same answer shape again, from Gitea's `GET /api/v1/user`. `scopes` always
 *  comes back empty: Gitea reports a token's scopes only on an endpoint that
 *  wants the account password and refuses the token being checked. */
export async function validateGiteaToken(
  serverUrl: string,
  token: string
): Promise<GitHubTokenValidation> {
  return getTransport().call("validate_gitea_token", { serverUrl, token })
}

/** CNB is its own API dialect: `https://api.cnb.cool` with a `Bearer` token. */
export async function validateCnbToken(
  serverUrl: string,
  token: string
): Promise<GitHubTokenValidation> {
  return getTransport().call("validate_cnb_token", { serverUrl, token })
}

export async function updateGitHubAccounts(
  settings: GitHubAccountsSettings
): Promise<GitHubAccountsSettings> {
  return getTransport().call("update_github_accounts", { settings })
}

export async function saveAccountToken(
  accountId: string,
  token: string
): Promise<void> {
  return getTransport().call("save_account_token", { accountId, token })
}

export async function getAccountToken(
  accountId: string
): Promise<string | null> {
  return getTransport().call("get_account_token", { accountId })
}

export async function deleteAccountToken(accountId: string): Promise<void> {
  return getTransport().call("delete_account_token", { accountId })
}

export async function mcpScanLocal(): Promise<LocalMcpScan> {
  return getTransport().call("mcp_scan_local")
}

export async function mcpListMarketplaces(): Promise<McpMarketplaceProvider[]> {
  return getTransport().call("mcp_list_marketplaces")
}

export async function mcpSearchMarketplace(params: {
  providerId: string
  query?: string | null
  limit?: number | null
}): Promise<McpMarketplaceItem[]> {
  return getTransport().call("mcp_search_marketplace", {
    providerId: params.providerId,
    query: params.query ?? null,
    limit: params.limit ?? null,
  })
}

export async function mcpGetMarketplaceServerDetail(params: {
  providerId: string
  serverId: string
}): Promise<McpMarketplaceServerDetail> {
  return getTransport().call("mcp_get_marketplace_server_detail", {
    providerId: params.providerId,
    serverId: params.serverId,
  })
}

export async function mcpInstallFromMarketplace(params: {
  providerId: string
  serverId: string
  apps: McpAppType[]
  specOverride?: Record<string, unknown> | null
  optionId?: string | null
  protocol?: string | null
  parameterValues?: Record<string, unknown> | null
}): Promise<LocalMcpServer> {
  return getTransport().call("mcp_install_from_marketplace", {
    providerId: params.providerId,
    serverId: params.serverId,
    apps: params.apps,
    specOverride: params.specOverride ?? null,
    optionId: params.optionId ?? null,
    protocol: params.protocol ?? null,
    parameterValues: params.parameterValues ?? null,
  })
}

export async function mcpUpsertLocalServer(params: {
  serverId: string
  spec: Record<string, unknown>
  apps: McpAppType[]
  /** The spec the editor loaded before the edit (omit for a new server): an
   * agent that keeps per-server settings of its own (Kiro) keeps them for
   * every field the edit left alone. */
  shownSpec?: Record<string, unknown> | null
}): Promise<LocalMcpServer> {
  return getTransport().call("mcp_upsert_local_server", {
    serverId: params.serverId,
    spec: params.spec,
    apps: params.apps,
    shownSpec: params.shownSpec ?? null,
  })
}

export async function mcpSetServerApps(
  serverId: string,
  apps: McpAppType[]
): Promise<LocalMcpServer | null> {
  return getTransport().call("mcp_set_server_apps", { serverId, apps })
}

export async function mcpRemoveServer(
  serverId: string,
  apps?: McpAppType[] | null
): Promise<boolean> {
  return getTransport().call("mcp_remove_server", {
    serverId,
    apps: apps ?? null,
  })
}

// Folder history commands

export async function loadFolderHistory(): Promise<FolderHistoryEntry[]> {
  return getTransport().call("load_folder_history")
}

export async function getFolder(folderId: number): Promise<FolderDetail> {
  return getTransport().call("get_folder", { folderId })
}

export async function listAllConversations(params?: {
  folder_ids?: number[] | null
  agent_type?: AgentType | null
  search?: string | null
  sort_by?: string | null
  status?: string | null
  include_children?: boolean | null
}): Promise<DbConversationSummary[]> {
  return getTransport().call("list_all_conversations", {
    folderIds: params?.folder_ids ?? null,
    agentType: params?.agent_type ?? null,
    search: params?.search ?? null,
    sortBy: params?.sort_by ?? null,
    status: params?.status ?? null,
    includeChildren: params?.include_children ?? null,
  })
}

export async function listChildConversations(
  parentConversationId: number
): Promise<DbConversationSummary[]> {
  return getTransport().call("list_child_conversations", {
    parentConversationId,
  })
}

export async function listOpenedTabs(): Promise<OpenedTabsSnapshot> {
  return getTransport().call("list_opened_tabs")
}

export async function saveOpenedTabs(
  items: OpenedTab[],
  expectedVersion: number,
  origin: string
): Promise<SaveTabsOutcome> {
  return getTransport().call("save_opened_tabs", {
    items,
    expectedVersion,
    origin,
  })
}

export async function listOpenFolderDetails(): Promise<FolderDetail[]> {
  return getTransport().call("list_open_folder_details")
}

export async function listAllFolderDetails(): Promise<FolderDetail[]> {
  return getTransport().call("list_all_folder_details")
}

export async function openFolderById(folderId: number): Promise<FolderDetail> {
  return getTransport().call("open_folder_by_id", { folderId })
}

export async function removeFolderFromWorkspace(
  folderId: number
): Promise<void> {
  return getTransport().call("remove_folder_from_workspace", { folderId })
}

export async function listFolderGroups(): Promise<FolderGroupDetail[]> {
  return getTransport().call("list_folder_groups", {})
}

export async function createFolderGroup(
  name: string,
  color?: FolderThemeColor
): Promise<FolderGroupDetail> {
  return getTransport().call("create_folder_group", { name, color })
}

/** Patch a group's name and/or color. An omitted field is left alone, so the
 *  rename dialog and the color picker never clobber each other. */
export async function updateFolderGroup(
  groupId: number,
  patch: { name?: string; color?: FolderThemeColor }
): Promise<FolderGroupDetail> {
  return getTransport().call("update_folder_group", { groupId, ...patch })
}

/** Delete a group. Member folders are NOT removed from the workspace — they
 *  return to the top level. */
export async function deleteFolderGroup(groupId: number): Promise<void> {
  return getTransport().call("delete_folder_group", { groupId })
}

/** Persist the whole sidebar layout after a drag. See {@link SidebarLayoutEntry}. */
export async function applySidebarLayout(
  entries: SidebarLayoutEntry[]
): Promise<void> {
  return getTransport().call("apply_sidebar_layout", { entries })
}

/** Move one folder into (`groupId`) or out of (`null`) a group, appending it to
 *  the target container. The context-menu path, which has no drop position. */
export async function setFolderGroup(
  folderId: number,
  groupId: number | null
): Promise<void> {
  return getTransport().call("set_folder_group", { folderId, groupId })
}

/** Every assistant, tombstones included, in display order. */
export async function assistantList(): Promise<AssistantInfo[]> {
  return getTransport().call("assistant_list", {})
}

// ─── Personal agent ────────────────────────────────────────────────────────
// Reads work in every process; actions go to the process running the agent
// and fail elsewhere with `errors.engineElsewhere`.

export async function personalAgentGet(
  bot?: number | null
): Promise<PersonalAgentSnapshot> {
  return getTransport().call("personal_agent_get", { botId: bot ?? null })
}

export async function personalAgentSave(
  draft: PersonalAgentDraft,
  bot?: number | null
): Promise<PersonalAgentInfo> {
  return getTransport().call("personal_agent_save", {
    draft,
    botId: bot ?? null,
  })
}

/** A page older than `beforeId` (the newest without), never cutting a turn
 *  — or, with `sinceId`, every row from `sinceId` up to `beforeId` (none and
 *  `too_far` when that is more than one read returns). */
export async function personalAgentTimeline(
  beforeId?: number | null,
  limit?: number,
  sinceId?: number | null,
  bot?: number | null
): Promise<TimelinePage> {
  return getTransport().call("personal_agent_timeline", {
    beforeId: beforeId ?? null,
    limit: limit ?? null,
    sinceId: sinceId ?? null,
    botId: bot ?? null,
  })
}

/** Rows by id (at most 100). */
export async function personalAgentTimelineRows(
  ids: number[],
  bot?: number | null
): Promise<TimelineRow[]> {
  return getTransport().call("personal_agent_timeline_rows", {
    ids,
    botId: bot ?? null,
  })
}

/** Rows changed since `since` (inclusive), or past `after`, from `minId` up. */
export async function personalAgentTimelineUpdatedSince(
  since: string | null,
  after: TimelineCursor | null,
  minId: number | null,
  bot?: number | null
): Promise<TimelineChanges> {
  return getTransport().call("personal_agent_timeline_updated_since", {
    since,
    after,
    minId,
    botId: bot ?? null,
  })
}

export async function personalAgentSend(
  text: string,
  blocks?: unknown[] | null,
  replyTo?: number | null,
  bot?: number | null,
  /** The button of the quoted reply's card it came from (9.2). */
  card?: CardClick | null,
  /** The assistant's question it answers (`ItemInfo.id`). */
  answersItem?: number | null
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_send", {
    text,
    blocks: blocks && blocks.length > 0 ? blocks : null,
    replyTo: replyTo ?? null,
    botId: bot ?? null,
    card: card ?? null,
    answersItem: answersItem ?? null,
  })
}

/** Record what a button of a card in an assistant's reply did (9.2): the
 *  reply row, as it now is. */
export async function personalAgentCardAct(
  bot: number | null | undefined,
  rowId: number,
  element: string,
  act: { action: "pa.item"; label?: string | null; op?: string | null }
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_card_act", {
    botId: bot ?? null,
    rowId,
    element,
    action: act.action,
    label: act.label ?? null,
    op: act.op ?? null,
  })
}

export async function personalAgentCancel(bot?: number | null): Promise<void> {
  return getTransport().call("personal_agent_cancel", { botId: bot ?? null })
}

/** [Retry] on a failed row of the activity: the work again, or — no
 *  assistant handed it out — the board's failed task; as the row read it
 *  (`expectUpdatedAt`), refused when it changed since. */
export async function personalAgentWorkRetry(
  bot: number | null,
  target: { dispatchId: number } | { taskId: number },
  expectUpdatedAt: string,
  /** Work that is a board task's: the task's version as the row read it. */
  expectTaskUpdatedAt?: string | null
): Promise<{ dispatch_id?: number; task_id?: number; retry_of?: number }> {
  return getTransport().call("personal_agent_work_retry", {
    botId: bot ?? null,
    dispatchId: "dispatchId" in target ? target.dispatchId : null,
    taskId: "taskId" in target ? target.taskId : null,
    expectUpdatedAt,
    expectTaskUpdatedAt: expectTaskUpdatedAt ?? null,
  })
}

/** [Hand to {name}] on a failed row: the work's assistant asked to look
 *  into it, as the row read it. */
export async function personalAgentDispatchHand(
  bot: number | null,
  dispatchId: number,
  expectUpdatedAt: string
): Promise<void> {
  return getTransport().call("personal_agent_dispatch_hand", {
    botId: bot ?? null,
    dispatchId,
    expectUpdatedAt,
  })
}

/** What merging a watched pull request from the activity came to. */
export interface PrMergeOutcome {
  outcome:
    | "merging"
    | "merged"
    | "failed"
    | "asked"
    | "refused"
    | "unread"
    | "changed"
  notice_id?: number
  why?: string
}

/** [Merge PR] on the activity: the watched pull request merged at the head
 *  the row read. */
export async function personalAgentPrMerge(
  bot: number | null,
  watchId: number,
  headSha: string
): Promise<PrMergeOutcome> {
  return getTransport().call("personal_agent_pr_merge", {
    botId: bot ?? null,
    watchId,
    headSha,
  })
}

/** [Ask again] on the activity: the message matter `itemId` waits on, its
 *  receiver's turn over without an answer, asked again. Whether this press
 *  asked (`false`: asked a moment ago). */
export async function personalAgentMessageNudge(
  bot: number | null,
  itemId: number
): Promise<boolean> {
  return getTransport().call("personal_agent_message_nudge", {
    botId: bot ?? null,
    itemId,
  })
}

/** Stop the assistant's turn of batch `batchId` only — the one a row of the
 *  activity read: one over already, or another begun since, is left.
 *  Whether it was stopped. */
export async function personalAgentCancelTurn(
  bot: number | null,
  batchId: number
): Promise<boolean> {
  return getTransport().call("personal_agent_cancel_turn", {
    botId: bot ?? null,
    batchId,
  })
}

/** "Stop everything": all the assistant has going — its turn, the work it
 *  dispatched, the messages nobody started on. */
export async function personalAgentStopAll(bot?: number | null): Promise<void> {
  return getTransport().call("personal_agent_stop_all", { botId: bot ?? null })
}

/** Change settings item by item: the account's preferences and team, or
 *  assistant `bot`'s own. Returns what changed. */
export async function personalAgentSettingsPatch(
  changes: PersonalAgentSettingChange[],
  bot?: number | null
): Promise<PersonalAgentApplied[]> {
  return getTransport().call("personal_agent_settings_patch", {
    changes,
    botId: bot ?? null,
  })
}

/** The owner's assistants, primary first. */
/** The roster: every assistant with how the owner arranged it and its
 *  live state (8.3). */
export async function personalAgentBots(): Promise<RosterEntry[]> {
  return getTransport().call("personal_agent_bots", {})
}

/** The documents an assistant wrote in its working directory, newest
 *  first. */
export async function personalAgentOutputs(
  botId?: number | null
): Promise<PersonalAgentOutputDoc[]> {
  return getTransport().call("personal_agent_outputs", { botId })
}

/** One of those documents, as text. */
export async function personalAgentOutputRead(
  botId: number | null | undefined,
  path: string
): Promise<string> {
  return getTransport().call("personal_agent_output_read", { botId, path })
}

/** Arrange an assistant on the roster (4.14). */
export async function personalAgentRosterAct(
  botId: number,
  act: RosterAct
): Promise<void> {
  return getTransport().call("personal_agent_roster_act", { botId, act })
}

/** The steps the brain's turn in flight went through. */
export async function personalAgentTurnSteps(
  botId?: number | null
): Promise<StepLine[]> {
  return getTransport().call("personal_agent_turn_steps", { botId })
}

/** Settle one of an assistant's open matters: done, dropped, later (it
 *  waits on time, no due), or snoozed until `until` — `15m`, `1h`,
 *  `tomorrow` (tomorrow morning) or an ISO 8601 time with its offset. A
 *  snooze without `until` is `later`. */
export async function personalAgentItemAct(
  botId: number | null | undefined,
  itemId: number,
  act: "done" | "skip" | "drop" | "later" | "snooze",
  until?: "15m" | "1h" | "tomorrow" | (string & {}),
  /** Where the owner did it: the activity panel (taken back with the
   *  result's `undo`) or a card the assistant drew. */
  from: "panel" | "card" = "panel",
  /** The matter's `updated_at` as the button read it: refused
   *  (`matterErrors.changed`) when it was written since. */
  expectUpdatedAt: string | null = null
): Promise<ItemActResult> {
  return getTransport().call("personal_agent_item_act", {
    botId,
    itemId,
    act,
    until: until ?? null,
    from,
    expectUpdatedAt,
  })
}

/** Take back the owner's act on a matter from the panel (`undo`, the token
 *  the act gave): within ten minutes, while nothing changed since. */
export async function personalAgentItemUndo(
  botId: number | null | undefined,
  itemId: number,
  undo: number
): Promise<ItemInfo> {
  return getTransport().call("personal_agent_item_undo", {
    botId,
    itemId,
    undo,
  })
}

/** One codeg window's beat (6.2, 1.12): whether it has the focus, and how
 *  long since the last key or pointer input in it (`null`: none yet).
 *  Whether the owner is in codeg after it. */
export async function personalAgentPresence(
  window: string,
  focused: boolean,
  idleMs: number | null,
  typedMs: number | null = null,
  viewing: number | null = null,
  /** The session (conversation) this window's workspace has in front. */
  viewingConversation: number | null = null
): Promise<PersonalAgentPresence> {
  return getTransport().call("personal_agent_presence", {
    window,
    focused,
    idleMs,
    typedMs,
    viewing,
    viewingConversation,
  })
}

/** Hand this device's notification switch and "hide contents" to the
 *  desktop backend, which posts the assistants' notifications itself
 *  (1.13). The local shell's: they are this screen's settings. */
export async function notificationPrefsSync(
  enabled: boolean,
  hideBody: boolean
): Promise<void> {
  return getShellTransport().call("notification_prefs_sync", {
    enabled,
    hideBody,
  })
}

/** An assistant's avatar as PNGs (base64, no `data:` prefix): the icon of
 *  the notifications the desktop backend posts (1.13), and the strip of
 *  frames its menu bar shows (10.10). `null`: it has none — an old one
 *  goes. */
export async function personalAgentAvatarPng(
  botId: number,
  png: string | null,
  tray: string | null
): Promise<void> {
  return getTransport().call("personal_agent_avatar_png", {
    botId,
    png,
    tray,
  })
}

/** The "about you" page (1.12): the owner's time zone, the record's switch,
 *  whether they are in codeg, and the hours codeg sees. */
/** "Today" (6.3): what waits on the owner anywhere in codeg, what the
 *  assistants keep an eye on, the rest of the day, what was done today. */
export async function personalAgentToday(): Promise<PersonalAgentToday> {
  return getTransport().call("personal_agent_today", {})
}

/** The activity tab's one list (C1): "today", the assistant's open
 *  matters and its routines, merged into four groups by the server, read
 *  from one snapshot. A part that could not be read fails it all. */
export async function personalAgentActivity(
  bot?: number | null
): Promise<PersonalAgentActivity> {
  return getTransport().call("personal_agent_activity", { botId: bot ?? null })
}

/** The work an ignored row is of: its dispatch — or, a watched pull
 *  request's row, its watch — and its board task's `updated_at` as the row
 *  read it (`at` null: as it is now). */
export interface WorkIgnoreHand {
  dispatchId: number | null
  watchId?: number | null
  at: string | null
}

/** [Ignore] on a row waiting on the owner: `mark` (`ActivityRow.dismiss`),
 *  the row as it stood, out of every list until it moves on. `hand`: the
 *  row is of a piece of the assistant's work, ignored with it as its board
 *  task stands — as the row read it (`RowTask.updated_at`), or `at` null:
 *  as it is now — so its assistant's roster line lets it go too. */
export async function personalAgentActivityDismiss(
  mark: string,
  hand?: WorkIgnoreHand | null
): Promise<void> {
  return getTransport().call("personal_agent_activity_dismiss", {
    mark,
    hand: hand ?? null,
  })
}

/** [Ignore] on a card waiting on the owner — in the conversation, or its
 *  activity row: the card as it stands waits on nobody until it moves on
 *  (out of the face, the roster and the activity), still answerable. */
export async function personalAgentNoticeIgnore(
  noticeId: number,
  /** What it answers to, as the owner saw it — refused when the card has
   *  moved on since, so what it is now is never hidden by mistake: where it
   *  stood (`phase`), its notice as the row read it (`updatedAt`); and the
   *  row's own mark kept with the card's in one write (`rowMark`), for a
   *  row that waits on more than the card. */
  expect: {
    phase?: string | null
    updatedAt?: string | null
    rowMark?: string | null
    /** The work the row is of, ignored with the card as it stands. */
    hand?: WorkIgnoreHand | null
  }
): Promise<void> {
  return getTransport().call("personal_agent_notice_ignore", {
    noticeId,
    expect,
  })
}

/** An assistant's routines, with their latest runs (6.9). */
export async function personalAgentRoutines(
  bot?: number | null
): Promise<Routine[]> {
  return getTransport().call("personal_agent_routines", { botId: bot ?? null })
}

/** A routine's runs, newest first. */
export async function personalAgentRoutineRuns(
  routineId: number,
  limit?: number
): Promise<RoutineRun[]> {
  return getTransport().call("personal_agent_routine_runs", {
    routineId,
    limit: limit ?? null,
  })
}

/** Save a routine from the editor: made (and run once as a trial) when
 *  `routineId` is null, else changed. `noticeId`: the card it came from. */
export async function personalAgentRoutineSave(
  bot: number | null | undefined,
  routineId: number | null,
  draft: RoutineDraft,
  noticeId?: number | null
): Promise<Routine> {
  return getTransport().call("personal_agent_routine_save", {
    botId: bot ?? null,
    routineId,
    draft,
    noticeId: noticeId ?? null,
  })
}

/** Run a routine now, pause, resume or delete it. */
/** codeg's proposal rules (6.7): muted from a card, lowered after the
 *  owner kept dismissing their cards, and how their cards fared. */
export async function personalAgentRules(): Promise<ProposalRuleView[]> {
  return getTransport().call("personal_agent_rules", {})
}

/** Put a rule codeg lowered back where it was. */
export async function personalAgentRuleReset(
  rule: ProposalRule
): Promise<ProposalRuleView[]> {
  return getTransport().call("personal_agent_rule_reset", { rule })
}

export async function personalAgentRoutineAct(
  bot: number | null | undefined,
  routineId: number,
  action: RoutineAction
): Promise<Routine> {
  return getTransport().call("personal_agent_routine_act", {
    botId: bot ?? null,
    routineId,
    action,
  })
}

export async function personalAgentProfile(): Promise<PersonalAgentProfile> {
  return getTransport().call("personal_agent_profile", {})
}

/** The owner changes their profile (5.3): their hours, a project codeg is
 *  not to mind, or clearing what codeg learned. The page comes back anew. */
export async function personalAgentProfileUpdate(
  op: PersonalAgentProfileOp
): Promise<PersonalAgentProfile> {
  return getTransport().call("personal_agent_profile_update", { op })
}

/** Each assistant's grade over the last 30 days. */
export async function personalAgentGrades(): Promise<PersonalAgentGrades> {
  return getTransport().call("personal_agent_grades", {})
}

/** The time machine (8.2): what was said and done before, as the
 *  assistants' `history_search` finds it. `since` is `YYYY-MM-DD` or `7d`. */
export async function personalAgentHistorySearch(params: {
  query: string
  scope?: PersonalAgentHistoryScope
  since?: string
  projectId?: number
  limit?: number
}): Promise<PersonalAgentHistoryResults> {
  return getTransport().call("personal_agent_history_search", {
    query: params.query,
    scope: params.scope ?? null,
    since: params.since ?? null,
    projectId: params.projectId ?? null,
    limit: params.limit ?? null,
  })
}

/** How far the time machine's index is. */
export async function personalAgentHistoryStatus(): Promise<PersonalAgentHistoryStatus> {
  return getTransport().call("personal_agent_history_status", {})
}

/** Build the time machine's index again, from nothing, at once. */
export async function personalAgentHistoryRebuild(): Promise<PersonalAgentHistoryStatus> {
  return getTransport().call("personal_agent_history_rebuild", {})
}

/** Stop one piece of handed-out work from its card (8.5), with what the
 *  card read: the dispatch's version and, for a board task's, the task's
 *  run and version — a card that read it before it changed is told
 *  `changed`, and nothing is stopped. */
export async function personalAgentDispatchStop(
  botId: number | null | undefined,
  dispatchId: number,
  expect: {
    updatedAt?: string | null
    runSeq?: number | null
    taskUpdatedAt?: string | null
  } = {}
): Promise<StopReply> {
  return getTransport().call("personal_agent_dispatch_stop", {
    botId,
    dispatchId,
    expectUpdatedAt: expect.updatedAt ?? null,
    expectRunSeq: expect.runSeq ?? null,
    expectTaskUpdatedAt: expect.taskUpdatedAt ?? null,
  })
}

/** The owner answers a piece of work's question or plan approval on an ask
 *  card (7.3.1): the card of the assistant answering it, or its mirror.
 *  The first answer wins; a late one is told whose did. */
export async function personalAgentAskAnswer(params: {
  askId: number
  answer?: QuestionAnswer
  decision?: AskPlanDecision
  feedback?: string | null
}): Promise<AskAnswerOutcome> {
  return getTransport().call("personal_agent_ask_answer", {
    askId: params.askId,
    answer: params.answer,
    decision: params.decision,
    feedback: params.feedback ?? undefined,
  })
}

/** Where a conversation opens: its project and agent (a session link in a
 *  reply). */
export async function personalAgentConversationTarget(
  conversationId: number
): Promise<ConversationTarget> {
  return getTransport().call("personal_agent_conversation_target", {
    conversationId,
  })
}

/** Make a work assistant from a name (4.12). */
export async function personalAgentBotCreate(
  draft: BotCreateDraft
): Promise<BotMade> {
  return getTransport().call("personal_agent_bot_create", { draft })
}

/** Copy a work assistant (4.14). */
export async function personalAgentBotCopy(
  botId: number,
  name: string,
  locale: string
): Promise<BotMade> {
  return getTransport().call("personal_agent_bot_copy", {
    botId,
    name,
    locale,
  })
}

/** What deleting a work assistant touches. */
export async function personalAgentBotImpact(
  botId: number
): Promise<BotImpact> {
  return getTransport().call("personal_agent_bot_impact", { botId })
}

export async function personalAgentBotDelete(
  botId: number,
  options: BotDeleteOptions
): Promise<void> {
  return getTransport().call("personal_agent_bot_delete", { botId, options })
}

/** An answer on a choice card: a choice's key (with `projectId` when it asks
 *  for one), or the owner's own words. */
export async function personalAgentChoiceAnswer(
  noticeId: number,
  answer: {
    key?: string
    text?: string
    projectId?: number | null
    /** A card of several questions, answered whole (none: skipped). */
    answers?: PersonalAgentChoicePick[]
  },
  bot?: number | null
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_choice_answer", {
    noticeId,
    key: answer.key ?? null,
    text: answer.text ?? null,
    projectId: answer.projectId ?? null,
    answers: answer.answers ?? null,
    botId: bot ?? null,
  })
}

/** The projects the assistants may keep an eye on (`prefs.projects`):
 *  each open project and its forge as this machine knows it — nothing
 *  asked of a forge. */
export async function personalAgentMeetProjects(): Promise<
  PersonalAgentMeetProject[]
> {
  return getTransport().call("personal_agent_meet_projects", {})
}

/** [Find one] on the card asking to find one thing: codeg looks in the
 *  projects watched for one thing to help with at once (5.4). */
export async function personalAgentStarter(
  noticeId: number,
  bot?: number | null
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_starter", {
    noticeId,
    botId: bot ?? null,
  })
}

/** A thread between assistants, as assistant `bot` sees it. */
export async function personalAgentThread(
  threadId: number,
  bot?: number | null
): Promise<ThreadView> {
  return getTransport().call("personal_agent_thread", {
    threadId,
    botId: bot ?? null,
  })
}

export async function personalAgentCompact(bot?: number | null): Promise<void> {
  return getTransport().call("personal_agent_compact", { botId: bot ?? null })
}

export async function personalAgentNewSession(
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_new_session", {
    botId: bot ?? null,
  })
}

export async function personalAgentResumeAutoCompact(
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_resume_auto_compact", {
    botId: bot ?? null,
  })
}

export async function personalAgentKeepalive(
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_keepalive", { botId: bot ?? null })
}

export async function personalAgentResend(
  rowId: number,
  bot?: number | null
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_resend", {
    rowId,
    botId: bot ?? null,
  })
}

/** The owner has seen the timeline up to row `upTo`. */
export async function personalAgentMarkSeen(
  upTo: number,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_mark_seen", {
    upTo,
    botId: bot ?? null,
  })
}

/** The owner's answer on a native card: `accept` runs what it holds as the
 *  card shows it (a proposal; an uncertain step, again), `dismiss` closes it.
 *  Resolves to the card's row as it now stands — `acting` while what it runs
 *  is still on its way. */
export async function personalAgentNoticeAct(
  noticeId: number,
  /** `accept` / `dismiss`; a stop card's `stop:<message id>`; a changed
   *  card's `undo`, or `undo:<assistant id>` for one assistant it made, and
   *  a suggested team's `accept:<templates>`; a reminder card's `done`,
   *  `snooze:<15m|1h|tomorrow>` or `hand_over`; getting to know the owner:
   *  the projects card's `skip`, the first-thing card's `hand` (with its
   *  words), `next` and `dismiss`, and `done` or `team` on what the
   *  assistants do on their own; an acceptance card's `revise` (send it
   *  back with the card's words), `accept` or `recheck` (7.5). */
  action: NoticeAction,
  bot?: number | null,
  /** `hand_over` and `hand`: the owner's words, posted as their message
   *  quoting the card. */
  text?: string,
  /** `hand_over` from a matter's row: the matter's `updated_at` as the
   *  button read it — refused (`matterErrors.changed`), nothing handed
   *  over, when it was written since. */
  expectUpdatedAt: string | null = null
): Promise<TimelineRow> {
  return getTransport().call("personal_agent_notice_act", {
    noticeId,
    action,
    botId: bot ?? null,
    text: text ?? null,
    expectUpdatedAt,
  })
}

/** What the owner can answer on a native card. */
export type NoticeAction =
  | "accept"
  | "dismiss"
  | "undo"
  | `undo:${number}`
  | `stop:${number}`
  | "unwatch"
  | "done"
  | "snooze:15m"
  | "snooze:1h"
  | "snooze:tomorrow"
  | "hand_over"
  // [Hand again] on the activity (6.5): a reminder handed over before,
  // whose assistant's turn on it is over.
  | "hand_again"
  | `accept:${string}`
  | "skip"
  | "hand"
  | "next"
  | "revise"
  | "recheck"
  | "retry"
  | "resume"
  // codeg's proposal rule cards (6.7): their next steps, and "don't suggest
  // these" on any suggestion.
  | "mute"
  | "check"
  | "remind"
  | "open"
  | "summary"
  | "close"
  // A watched pull request's card (7.4): have its task fix it, hand it the
  // feedback.
  | "fix"
  | "forward"
  | "rebase"
  // The weekly review's questions (6.6): show changes first; hide or (once
  // the page deleted it) delete an idle work assistant.
  | "ask_first"
  | "hide"
  | "delete"
  // A plan's card (7.6): start (or go on), stop, end; a step confirmed or
  // canceled; a change taken back (`undo:<change>`).
  | "start"
  | "stop"
  | "cancel"
  | `confirm:${number}`
  | `cancel_step:${number}`
  // A tidy-up's or a process skill's card (7.7, 7.8): a draft applied (or
  // let go with "dismiss"), a skill turned off or on (and "delete").
  | "apply"
  | "disable"
  | "enable"

export async function personalAgentAnswerQuestion(
  questionId: string,
  answer: QuestionAnswer,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_answer_question", {
    questionId,
    answer,
    botId: bot ?? null,
  })
}

export async function personalAgentAnswerPlan(
  approvalId: string,
  answer: PlanApprovalAnswer,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_answer_plan", {
    approvalId,
    answer,
    botId: bot ?? null,
  })
}

/** The assistant page's mirror of a permission card: answer it and read the
 *  settlement (see `acpRespondPermissionSettlement`). */
export async function personalAgentRespondPermissionSettlement(
  requestId: string,
  optionId: string,
  bot?: number | null
): Promise<PermissionSettlement> {
  const raw = await getTransport().call<unknown>(
    "personal_agent_respond_permission",
    {
      requestId,
      optionId,
      botId: bot ?? null,
    }
  )
  return readPermissionSettlement(raw)
}

/** Answer a mirrored permission card. Same contract as `acpRespondPermission`:
 *  rejects with `PermissionAnswerRefusedError` while the request stays open. */
export async function personalAgentRespondPermission(
  requestId: string,
  optionId: string,
  bot?: number | null
): Promise<void> {
  return permissionAnswerOrThrow(
    await personalAgentRespondPermissionSettlement(requestId, optionId, bot)
  )
}

export async function personalAgentItems(
  status?: "active" | "all" | "done",
  bot?: number | null
): Promise<ItemInfo[]> {
  return getTransport().call("personal_agent_items", {
    status: status ?? null,
    botId: bot ?? null,
  })
}

/** Dispatches newest first: these `ids`, or the latest `limit` of `mode`. */
export async function personalAgentDispatches(
  mode?: DispatchMode | null,
  limit?: number | null,
  ids?: number[] | null,
  bot?: number | null
): Promise<DispatchInfo[]> {
  return getTransport().call("personal_agent_dispatches", {
    mode: mode ?? null,
    limit: limit ?? null,
    ids: ids ?? null,
    botId: bot ?? null,
  })
}

export async function personalAgentStats(
  days?: number,
  bot?: number | null
): Promise<PersonalAgentStats> {
  return getTransport().call("personal_agent_stats", {
    days: days ?? null,
    botId: bot ?? null,
  })
}

export async function personalAgentFiles(
  bot?: number | null
): Promise<PersonalAgentFile[]> {
  return getTransport().call("personal_agent_files", { botId: bot ?? null })
}

export async function personalAgentFileSave(
  name: string,
  content: string,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_file_save", {
    name,
    content,
    botId: bot ?? null,
  })
}

/** A memory entry (`memory/<name>.md`), with the lines of the index that
 *  link to it; or a process skill (`process-skills/<name>/SKILL.md`), its folder. */
export async function personalAgentFileDelete(
  name: string,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_file_delete", {
    name,
    botId: bot ?? null,
  })
}

/** Turn one of an assistant's process skills (`name`, its folder) on or
 *  off (7.8): off, it is kept and not loaded. */
export async function personalAgentSkillSwitch(
  name: string,
  on: boolean,
  bot?: number | null
): Promise<void> {
  return getTransport().call("personal_agent_skill_switch", {
    name,
    on,
    botId: bot ?? null,
  })
}

/** "Is this right?" (10.3): have a message of an ordinary conversation
 *  checked — its last check, or (with `again`, once that one is over) a new
 *  one, handed out by the primary at once. `message` is all of it (its
 *  fingerprint is of all of it); `asked`, the owner's message it answered;
 *  `quote`, the sentence of it they selected. */
export async function personalAgentCheckMessage(args: {
  conversationId: number
  message: string
  asked?: string | null
  quote?: string | null
  again?: boolean
}): Promise<MessageCheck> {
  return getTransport().call("personal_agent_check_message", {
    conversationId: args.conversationId,
    message: args.message,
    asked: args.asked ?? null,
    quote: args.quote ?? null,
    again: args.again ?? false,
  })
}

/** The latest check of each message of a conversation (10.3). */
export async function personalAgentChecks(
  conversationId: number
): Promise<MessageCheck[]> {
  return getTransport().call("personal_agent_checks", { conversationId })
}

/** `null` returns to the data directory's default. `locale` is the UI's: the
 *  language of the template files of a directory made anew. */
export async function personalAgentSetWorkdir(
  path: string | null,
  locale?: string,
  bot?: number | null
): Promise<PersonalAgentInfo> {
  return getTransport().call("personal_agent_set_workdir", {
    path,
    locale,
    botId: bot ?? null,
  })
}

export async function listConversationTags(): Promise<ConversationTagDetail[]> {
  return getTransport().call("list_conversation_tags", {})
}

/** Create a tag. `folderId: null` makes it global; a folder id scopes it to
 *  that folder's family (a worktree child resolves to its root). */
export async function createConversationTag(args: {
  folderId: number | null
  name: string
  color: string
}): Promise<ConversationTagDetail> {
  return getTransport().call("create_conversation_tag", args)
}

/** Rename and/or recolour a tag. An omitted field is left alone. */
export async function updateConversationTag(
  tagId: number,
  patch: { name?: string; color?: string }
): Promise<ConversationTagDetail> {
  return getTransport().call("update_conversation_tag", { tagId, ...patch })
}

/** Delete a tag; it comes off every conversation that carried it. */
export async function deleteConversationTag(tagId: number): Promise<void> {
  return getTransport().call("delete_conversation_tag", { tagId })
}

/** Persist one scope's order after a drag: its complete list, first to last. */
export async function reorderConversationTags(tagIds: number[]): Promise<void> {
  return getTransport().call("reorder_conversation_tags", { tagIds })
}

/** The branch tag setting: off, in its default colour, until first saved. */
export async function getConversationBranchTag(): Promise<ConversationBranchTag> {
  return getTransport().call("get_conversation_branch_tag", {})
}

/** Save the branch tag setting whole; resolves to it as stored (the colour
 *  normalized). */
export async function updateConversationBranchTag(
  setting: ConversationBranchTag
): Promise<ConversationBranchTag> {
  return getTransport().call("update_conversation_branch_tag", {
    enabled: setting.enabled,
    color: setting.color,
  })
}

/**
 * Put tags on / take tags off one conversation — a delta, so two windows
 * toggling different tags at once both land. Resolves to the conversation's
 * fresh summary (the same one broadcast on `conversation://changed`).
 */
export async function updateConversationTags(args: {
  conversationId: number
  add?: number[]
  remove?: number[]
}): Promise<DbConversationSummary> {
  return getTransport().call("update_conversation_tags", {
    conversationId: args.conversationId,
    add: args.add ?? [],
    remove: args.remove ?? [],
  })
}

export async function updateFolderColor(
  folderId: number,
  color: FolderThemeColor
): Promise<FolderDetail> {
  return getTransport().call("update_folder_color", { folderId, color })
}

export async function updateFolderAlias(
  folderId: number,
  alias: string | null
): Promise<FolderDetail> {
  return getTransport().call("update_folder_alias", { folderId, alias })
}

export async function updateFolderDefaultAgent(
  folderId: number,
  defaultAgentType: AgentType | null
): Promise<FolderDetail> {
  return getTransport().call("update_folder_default_agent", {
    folderId,
    defaultAgentType,
  })
}

/** Limits a folder to `ids` of an agent's sources; none lifts the limit. A
 *  worktree has its repository's limits: that folder is set, and returned. */
export async function setFolderSourceLimits(
  folderId: number,
  kind: AgentType,
  ids: AgentInstanceId[]
): Promise<FolderDetail> {
  return getTransport().call("folder_set_source_limits", {
    folderId,
    kind,
    ids,
  })
}

export async function importLocalConversations(
  folderId: number
): Promise<ImportResult> {
  return getTransport().call("import_local_conversations", { folderId })
}

/** Walk every local agent's session store and reconcile against the DB for the
 *  import picker. Slow (filesystem-bound); per-agent progress arrives on the
 *  `import-scan://progress` side-channel while this call is in flight. */
export async function scanImportableSessions(): Promise<ScanResult> {
  return getTransport().call("scan_importable_sessions", {})
}

/** Batch-import the selected scanned sessions. The backend re-walks the local
 *  stores (disk is the source of truth), creates or reopens each target folder,
 *  and broadcasts `folder://changed` + one `conversations://bulk-changed` so
 *  every window's sidebar converges. Rejected while another import runs. */
export async function importSelectedSessions(
  selections: SelectedSessionKey[]
): Promise<ImportSelectedResult> {
  return getTransport().call("import_selected_sessions", { selections })
}

/**
 * Fetch a conversation's detail, optionally windowed:
 * - `{ tailTurns }` — last N turns, start aligned to a user-round boundary
 * - `{ fromIndex }` — exact slice `turns[fromIndex..]` (window refresh)
 * No window → legacy full response (also what an old server returns for any
 * request; the windowed fields are then absent).
 * `withoutReplies` leaves the agent's turns empty and the user's without their
 * pictures: nearly all of the size, and the transcript has them.
 */
export async function getFolderConversation(
  conversationId: number,
  window?: {
    tailTurns?: number
    fromIndex?: number
    withoutReplies?: boolean
  },
  options?: CallOptions
): Promise<DbConversationDetail> {
  return getTransport().call(
    "get_folder_conversation",
    {
      conversationId,
      ...(window?.tailTurns != null ? { tailTurns: window.tailTurns } : {}),
      ...(window?.fromIndex != null ? { fromIndex: window.fromIndex } : {}),
      ...(window?.withoutReplies ? { withoutReplies: true } : {}),
    },
    options
  )
}

export async function removeFolderFromHistory(path: string): Promise<void> {
  return getTransport().call("remove_folder_from_history", { path })
}

export async function createFolderDirectory(path: string): Promise<void> {
  return getTransport().call("create_folder_directory", { path })
}

export async function cloneRepository(
  url: string,
  targetDir: string,
  credentials?: GitCredentials | null
): Promise<void> {
  return getTransport().call("clone_repository", {
    url,
    targetDir,
    credentials: credentials ?? null,
  })
}

export async function getGitBranch(path: string): Promise<string | null> {
  return getTransport().call("get_git_branch", { path })
}

export async function getGitHead(path: string): Promise<GitHeadInfo> {
  return getTransport().call("get_git_head", { path })
}

export async function gitInit(path: string): Promise<void> {
  return getTransport().call("git_init", { path })
}

export async function gitPull(
  path: string,
  credentials?: GitCredentials | null
): Promise<GitPullResult> {
  return getTransport().call("git_pull", {
    path,
    credentials: credentials ?? null,
  })
}

export async function gitStartPullMerge(
  path: string,
  upstreamCommit?: string | null
): Promise<void> {
  return getTransport().call("git_start_pull_merge", { path, upstreamCommit })
}

export async function gitHasMergeHead(path: string): Promise<boolean> {
  return getTransport().call("git_has_merge_head", { path })
}

export async function gitFetch(
  path: string,
  credentials?: GitCredentials | null
): Promise<string> {
  return getTransport().call("git_fetch", {
    path,
    credentials: credentials ?? null,
  })
}

/**
 * Update a branch WITHOUT checking it out. The checked-out branch falls back to
 * a normal pull (so a conflict can still come back on `conflict`); any other
 * local branch is fast-forwarded from its upstream, and a remote branch
 * (`isRemote`, e.g. `origin/main`) only advances its remote-tracking ref.
 */
export async function gitUpdateBranch(
  path: string,
  branch: string,
  isRemote: boolean,
  credentials?: GitCredentials | null
): Promise<GitPullResult> {
  return getTransport().call("git_update_branch", {
    path,
    branch,
    isRemote,
    credentials: credentials ?? null,
  })
}

/** `branch` omitted (or null) reports on the checked-out branch. */
export async function gitPushInfo(
  path: string,
  branch?: string | null
): Promise<GitPushInfo> {
  return getTransport().call("git_push_info", {
    path,
    branch: branch ?? null,
  })
}

/**
 * Push a branch. `branch` omitted (or null) pushes the checked-out one; naming
 * one pushes it without checking it out (`git push <remote> <branch>`).
 */
export async function gitPush(
  path: string,
  remote?: string | null,
  credentials?: GitCredentials | null,
  folderId?: number | null,
  branch?: string | null
): Promise<GitPushResult> {
  return getTransport().call("git_push", {
    path,
    remote: remote ?? null,
    branch: branch ?? null,
    credentials: credentials ?? null,
    folderId: folderId ?? null,
  })
}

export async function gitNewBranch(
  path: string,
  branchName: string,
  startPoint?: string
): Promise<void> {
  return getTransport().call("git_new_branch", {
    path,
    branchName,
    startPoint: startPoint ?? null,
  })
}

export async function gitWorktreeAdd(
  path: string,
  branchName: string,
  worktreePath: string,
  base?: string | null
): Promise<string | null> {
  // The path the worktree was created at: an extension's
  // `worktree.create.before` may choose another (extensions plan §7.6).
  // `null` from a server older than that. `base`: what the branch starts
  // from (a commit or ref); omitted = HEAD.
  return getTransport().call<string | null>("git_worktree_add", {
    path,
    branchName,
    worktreePath,
    ...(base ? { base } : {}),
  })
}

export async function gitCheckout(
  path: string,
  branchName: string
): Promise<void> {
  return getTransport().call("git_checkout", { path, branchName })
}

export async function gitListBranches(path: string): Promise<string[]> {
  return getTransport().call("git_list_branches", { path })
}

export async function gitListAllBranches(path: string): Promise<GitBranchList> {
  return getTransport().call("git_list_all_branches", { path })
}

export async function gitMerge(
  path: string,
  branchName: string
): Promise<GitMergeResult> {
  return getTransport().call("git_merge", { path, branchName })
}

export async function gitRebase(
  path: string,
  branchName: string
): Promise<GitRebaseResult> {
  return getTransport().call("git_rebase", { path, branchName })
}

export async function gitDeleteBranch(
  path: string,
  branchName: string,
  force: boolean = false
): Promise<string> {
  return getTransport().call("git_delete_branch", {
    path,
    branchName,
    force,
  })
}

/**
 * Remove the worktree that has `branchName` checked out — the only way such a
 * branch can be deleted, since git refuses `branch -d` while a worktree holds
 * the ref. `deleteBranch` also takes the branch and the worktree's workspace
 * folder (its sessions move to the repo folder); `force` discards uncommitted
 * work in the worktree and force-deletes an unmerged branch.
 *
 * `sourceFolderId` is the folder the caller acts from — it only supplies the
 * re-parent target when the worktree folder has no recorded root.
 */
export async function gitRemoveWorktree(
  path: string,
  branchName: string,
  sourceFolderId: number,
  deleteBranch: boolean,
  force: boolean = false
): Promise<GitWorktreeRemoval> {
  return getTransport().call("git_remove_worktree", {
    path,
    branchName,
    sourceFolderId,
    deleteBranch,
    force,
  })
}

export async function gitDeleteRemoteBranch(
  path: string,
  remote: string,
  branch: string,
  credentials?: GitCredentials | null
): Promise<void> {
  return getTransport().call("git_delete_remote_branch", {
    path,
    remote,
    branch,
    credentials: credentials ?? null,
  })
}

export async function gitListConflicts(path: string): Promise<string[]> {
  return getTransport().call("git_list_conflicts", { path })
}

export async function gitConflictFileVersions(
  path: string,
  file: string
): Promise<GitConflictFileVersions> {
  return getTransport().call("git_conflict_file_versions", { path, file })
}

export async function gitResolveConflict(
  path: string,
  file: string,
  content: string
): Promise<void> {
  return getTransport().call("git_resolve_conflict", { path, file, content })
}

export async function gitAbortOperation(
  path: string,
  operation: string
): Promise<void> {
  return getTransport().call("git_abort_operation", { path, operation })
}

export async function gitContinueOperation(
  path: string,
  operation: string
): Promise<void> {
  return getTransport().call("git_continue_operation", { path, operation })
}

/**
 * How many `openAppWindow` calls are still waiting on each window name. Two
 * clicks on the same action are handed the very same reserved window, so a
 * failure may only tear it down once nothing else is still racing for it.
 */
const appWindowReservations = new Map<string, number>()

function reserveAppWindow(name: string): void {
  appWindowReservations.set(name, (appWindowReservations.get(name) ?? 0) + 1)
}

/** Drops one reservation and reports how many remain for that name. */
function releaseAppWindow(name: string): number {
  const remaining = Math.max(0, (appWindowReservations.get(name) ?? 1) - 1)
  if (remaining > 0) appWindowReservations.set(name, remaining)
  else appWindowReservations.delete(name)
  return remaining
}

/**
 * True while a window still shows the blank placeholder we reserved — i.e. it
 * holds nothing worth keeping. Reading `location` on a cross-origin window
 * throws; such a window is not one of ours, so treat it as occupied.
 */
function isBlankAppWindow(win: Window): boolean {
  try {
    return win.location.href === "about:blank"
  } catch {
    return false
  }
}

/**
 * Open a same-origin app window (commit / push / settings / …) whose target
 * path is only known after a backend round trip.
 *
 * The window must be RESERVED inside the click's own call stack: in web mode
 * that round trip is a real HTTP request, far longer than any browser's
 * user-activation window, so calling `window.open(path)` after the await is
 * reliably swallowed by the popup blocker. (Issue #410 is the markdown-link
 * variant of the same bug, where the gap was only a microtask.)
 *
 * Reserving with an EMPTY url is what makes this safe to retrofit: an empty
 * url never navigates, so a name that already maps to an open window is simply
 * handed back — preserving today's reuse-by-name behaviour, which
 * `openPushWindow` relies on to retarget an already-open push window. And
 * because no window features are passed, a `null` return really does mean
 * "blocked" here, unlike the `noreferrer` popups in ai-elements/link-safety.tsx
 * (those return null even on success).
 */
async function openAppWindow(
  name: string,
  resolvePath: () => Promise<{ path: string }>
): Promise<void> {
  // Inside the relay Shell the page replaces the app in the Shell's frame:
  // nothing to reserve, and no popup to be blocked.
  if (opensAppPagesInPlace()) {
    const { path } = await resolvePath()
    openAppPath(path, name)
    return
  }
  const win = window.open("", name)
  if (!win) {
    throw new Error(
      "Popup blocked by the browser. Allow popups for this site and try again."
    )
  }

  reserveAppWindow(name)
  try {
    const { path } = await resolvePath()
    win.location.href = path
  } catch (error) {
    // Tear the placeholder down only once nothing else is waiting on this name
    // AND nobody has navigated it meanwhile: a concurrent request for the same
    // window may still succeed, and it shares this exact window. Checking for
    // the blank placeholder (rather than remembering "I created it") is also
    // what keeps a window the user already had open — which always carries a
    // real document — from being closed by an unrelated failure.
    if (releaseAppWindow(name) === 0 && isBlankAppWindow(win)) win.close()
    throw error
  }
  releaseAppWindow(name)
}

export async function openMergeWindow(
  folderId: number,
  operation: string,
  upstreamCommit?: string | null
): Promise<void> {
  const locale = getCurrentEffectiveAppLocale()
  if (isDesktop()) {
    return getShellTransport().call("open_merge_window", {
      folderId,
      operation,
      upstreamCommit: upstreamCommit ?? null,
      locale,
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  return openAppWindow(`merge-${folderId}`, () =>
    getTransport().call<{ path: string }>("open_merge_window", {
      folderId,
      operation,
      upstreamCommit: upstreamCommit ?? null,
      locale,
    })
  )
}

export async function openStashWindow(folderId: number): Promise<void> {
  const locale = getCurrentEffectiveAppLocale()
  if (isDesktop()) {
    return getShellTransport().call("open_stash_window", {
      folderId,
      locale,
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  return openAppWindow(`stash-${folderId}`, () =>
    getTransport().call<{ path: string }>("open_stash_window", {
      folderId,
      locale,
    })
  )
}

/** `branch` preselects the push target; omitted means the checked-out branch. */
export async function openPushWindow(
  folderId: number,
  branch?: string | null
): Promise<void> {
  const locale = getCurrentEffectiveAppLocale()
  if (isDesktop()) {
    return getShellTransport().call("open_push_window", {
      folderId,
      locale,
      remoteConnectionId: getActiveRemoteConnectionId(),
      branch: branch ?? null,
    })
  }
  // Reusing the window NAME navigates an already-open push window to the new
  // URL, so the preselected branch applies there too (the desktop path gets the
  // same effect from the `push://retarget-branch` event).
  return openAppWindow(`push-${folderId}`, () =>
    getTransport().call<{ path: string }>("open_push_window", {
      folderId,
      locale,
      branch: branch ?? null,
    })
  )
}

export async function gitStashPush(
  path: string,
  message?: string,
  keepIndex?: boolean
): Promise<string> {
  return getTransport().call("git_stash_push", {
    path,
    message: message ?? null,
    keepIndex: keepIndex ?? false,
  })
}

export async function gitStashPop(
  path: string,
  stashRef?: string
): Promise<string> {
  return getTransport().call("git_stash_pop", {
    path,
    stashRef: stashRef ?? null,
  })
}

export async function gitStashList(path: string): Promise<GitStashEntry[]> {
  return getTransport().call("git_stash_list", { path })
}

export async function gitStashApply(
  path: string,
  stashRef: string
): Promise<string> {
  return getTransport().call("git_stash_apply", { path, stashRef })
}

export async function gitStashDrop(
  path: string,
  stashRef: string
): Promise<string> {
  return getTransport().call("git_stash_drop", { path, stashRef })
}

export async function gitStashClear(path: string): Promise<string> {
  return getTransport().call("git_stash_clear", { path })
}

export async function gitStashShow(
  path: string,
  stashRef: string
): Promise<GitStatusEntry[]> {
  return getTransport().call("git_stash_show", { path, stashRef })
}

export async function gitListRemotes(path: string): Promise<GitRemote[]> {
  return getTransport().call("git_list_remotes", { path })
}

export async function gitFetchRemote(
  path: string,
  name: string,
  credentials?: GitCredentials | null
): Promise<string> {
  return getTransport().call("git_fetch_remote", {
    path,
    name,
    credentials: credentials ?? null,
  })
}

export async function gitAddRemote(
  path: string,
  name: string,
  url: string
): Promise<void> {
  return getTransport().call("git_add_remote", { path, name, url })
}

export async function gitRemoveRemote(
  path: string,
  name: string
): Promise<void> {
  return getTransport().call("git_remove_remote", { path, name })
}

export async function gitSetRemoteUrl(
  path: string,
  name: string,
  url: string
): Promise<void> {
  return getTransport().call("git_set_remote_url", { path, name, url })
}

export async function gitStatus(
  path: string,
  showAllUntracked?: boolean
): Promise<GitStatusEntry[]> {
  return getTransport().call("git_status", {
    path,
    showAllUntracked: showAllUntracked ?? null,
  })
}

export async function gitDiff(path: string, file?: string): Promise<string> {
  return getTransport().call("git_diff", { path, file: file ?? null })
}

export async function gitDiffWithBranch(
  path: string,
  branch: string,
  file?: string
): Promise<string> {
  return getTransport().call("git_diff_with_branch", {
    path,
    branch,
    file: file ?? null,
  })
}

export async function gitShowDiff(
  path: string,
  commit: string,
  file?: string
): Promise<string> {
  return getTransport().call("git_show_diff", {
    path,
    commit,
    file: file ?? null,
  })
}

export async function gitShowFile(
  path: string,
  file: string,
  refName?: string
): Promise<string> {
  return getTransport().call("git_show_file", {
    path,
    file,
    refName: refName ?? null,
  })
}

export async function gitShowFileBase64(
  path: string,
  file: string,
  refName?: string,
  maxBytes?: number
): Promise<GitBlobBase64> {
  return getTransport().call("git_show_file_base64", {
    path,
    file,
    refName: refName ?? null,
    maxBytes: maxBytes ?? null,
  })
}

export async function gitIsTracked(
  path: string,
  file: string
): Promise<boolean> {
  return getTransport().call("git_is_tracked", { path, file })
}

export async function gitCommit(
  path: string,
  message: string,
  files: string[],
  folderId?: number | null
): Promise<GitCommitResult> {
  return getTransport().call("git_commit", {
    path,
    message,
    files,
    folderId: folderId ?? null,
  })
}

/**
 * Have an agent write a message for the commit `gitCommit(path, …, files)`
 * would make. Runs as long as the agent takes — there is no deadline on the
 * backend — so the call waits well past the transport defaults (60 s on web,
 * 30 s through the remote-desktop proxy); stop it with
 * `gitGenerateCommitMessageCancel(requestId)`.
 */
export async function gitGenerateCommitMessage(params: {
  requestId: string
  path: string
  folderId: number | null
  files: string[]
  draft: string | null
  /** The session's agent on its source (`lib/agent-pick`), used when the
   *  settings name none. */
  fallbackAgent: AgentType | null
}): Promise<GeneratedCommitMessage> {
  return getTransport().call(
    "git_generate_commit_message",
    {
      requestId: params.requestId,
      path: params.path,
      folderId: params.folderId,
      files: params.files,
      draft: params.draft,
      fallbackAgent: params.fallbackAgent,
    },
    { timeoutMs: 30 * 60_000 }
  )
}

/** Stop the generation started under `requestId` (a no-op once it ended). */
export async function gitGenerateCommitMessageCancel(
  requestId: string
): Promise<void> {
  return getTransport().call("git_generate_commit_message_cancel", {
    requestId,
  })
}

/** A project folder's own settings — `null` while it follows the global ones
 *  — or with `folderId` null the global settings. */
export async function getCommitMessageSettings(
  folderId: number | null
): Promise<CommitMessageSettings | null> {
  return getTransport().call("get_commit_message_settings", { folderId })
}

/** Save a project folder's own settings, or with `folderId` null the global
 *  ones. */
export async function setCommitMessageSettings(
  folderId: number | null,
  settings: CommitMessageSettings
): Promise<CommitMessageSettings> {
  return getTransport().call("set_commit_message_settings", {
    folderId,
    settings,
  })
}

/** Drop a project folder's own settings: it follows the global ones again. */
export async function deleteCommitMessageSettings(
  folderId: number
): Promise<void> {
  return getTransport().call("delete_commit_message_settings", { folderId })
}

export async function gitRollbackFile(
  path: string,
  file: string
): Promise<void> {
  return getTransport().call("git_rollback_file", { path, file })
}

export async function gitAddFiles(
  path: string,
  files: string[]
): Promise<void> {
  return getTransport().call("git_add_files", { path, files })
}

// Window management commands

// ─── Workspace folder links (multi-folder workspace) ───

/** Links currently registered for `folderId`, with their live on-disk status. */
export async function listFolderLinks(
  folderId: number
): Promise<FolderLinkDetail[]> {
  return getTransport().call("list_folder_links", { folderId })
}

/**
 * Dry run: what names the picked directories would get and which ones would be
 * skipped. Resolved server-side against the real filesystem, so the dialog can
 * show the final names before anything is created.
 */
export async function previewFolderLinks(
  folderId: number,
  paths: string[]
): Promise<FolderLinkPlan[]> {
  return getTransport().call("preview_folder_links", { folderId, paths })
}

/**
 * Create the links. Entries that can't be linked are skipped rather than
 * failing the batch — the result is what actually landed.
 */
export async function createFolderLinks(
  folderId: number,
  items: FolderLinkRequestItem[],
  gitExclude = true
): Promise<FolderLinkDetail[]> {
  return getTransport().call("create_folder_links", {
    folderId,
    items,
    gitExclude,
  })
}

/** Rename a link (moves the symlink; the target is untouched). */
export async function renameFolderLink(
  linkId: number,
  newName: string
): Promise<FolderLinkDetail> {
  return getTransport().call("rename_folder_link", { linkId, newName })
}

/** Recreate the symlink for a link whose on-disk entry went missing. */
export async function repairFolderLink(
  linkId: number
): Promise<FolderLinkDetail> {
  return getTransport().call("repair_folder_link", { linkId })
}

/**
 * Drop a link. With `deleteLink` the symlink is removed from the workspace
 * root; the directory it pointed at is never touched.
 */
export async function removeFolderLink(
  linkId: number,
  deleteLink = true
): Promise<void> {
  return getTransport().call("remove_folder_link", { linkId, deleteLink })
}

// ─── Conversation canvas ───

/** Input for `canvasCreateNode`. Binding fields are kind-specific (validated
 *  server-side): folder → folderId, group → folderGroupId, agent → agentType,
 *  conversation → conversationId; custom starts empty; note uses content;
 *  file and terminal use path. */
export interface CreateCanvasNodeInput {
  kind: CanvasNodeKind
  folderId?: number
  folderGroupId?: number
  agentType?: string
  conversationId?: number
  title?: string
  content?: string
  /** file → the document's absolute path; terminal → its working directory.
   *  Required for those two kinds, rejected for the rest. */
  path?: string
  color?: string
  /** Pinned grid axes (regions only); omitted / 0 = auto. */
  gridColumns?: number
  gridRows?: number
  x: number
  y: number
  width: number
  height: number
}

/** Field-by-field patch: absent = untouched, empty string clears a nullable
 *  text field. `memberAdd` / `memberRemove` are atomic server-side list ops
 *  (custom regions only). */
export interface CanvasNodePatchInput {
  title?: string
  content?: string
  color?: string
  collapsed?: boolean
  /** Pinned grid axes; regions only (a non-region patch is rejected). 0 = auto. */
  gridColumns?: number
  gridRows?: number
  x?: number
  y?: number
  width?: number
  height?: number
  memberAdd?: number
  memberRemove?: number
}

/** Input for `canvasGroupIntoRegion` — every "collect these conversations"
 *  gesture: box-select → new region, a pinned card dragged into a custom
 *  region, and two cards dropped onto each other. */
export interface GroupIntoRegionInput {
  /** Existing custom region to merge into. Omit to create a new one from the
   *  geometry below (which is then ignored — the frame is already placed). */
  targetRegionId?: number
  title?: string
  color?: string
  /** Conversations to seed the region with; duplicates collapse server-side. */
  memberIds: number[]
  /** Pinned cards the selection swallowed, deleted in the same transaction.
   *  Ids that aren't pinned cards are ignored, not rejected. */
  consumeNodeIds: number[]
  gridColumns?: number
  gridRows?: number
  /** Where a NEW region goes — all four together, or none at all when merging
   *  into an existing frame. A half-specified frame is rejected rather than
   *  silently placed. */
  x?: number
  y?: number
  width?: number
  height?: number
}

/** What the gesture actually committed — the region plus the pins that were
 *  really deleted (raced ids dropped), mirroring the `grouped` event payload. */
export interface GroupIntoRegionResult {
  node: CanvasNode
  deletedIds: number[]
}

/** Input for `canvasCreateBoard`. Every field optional — an unnamed board is
 *  a real board, titled "Untitled canvas" by the client. */
export interface CreateCanvasBoardInput {
  name?: string
  description?: string
  color?: string
}

/** Field-by-field board patch: absent = untouched, empty string clears. */
export interface CanvasBoardPatchInput {
  name?: string
  description?: string
  color?: string
}

/** Every canvas, most recently edited first, each with its node count and a
 *  thumbnail's worth of node footprints. */
export async function canvasListBoards(): Promise<CanvasBoardSummary[]> {
  return getTransport().call("canvas_list_boards", {})
}

export async function canvasCreateBoard(
  input: CreateCanvasBoardInput
): Promise<CanvasBoard> {
  return getTransport().call("canvas_create_board", { input })
}

export async function canvasUpdateBoard(
  boardId: number,
  patch: CanvasBoardPatchInput
): Promise<CanvasBoard> {
  return getTransport().call("canvas_update_board", { boardId, patch })
}

/** Delete a board and everything on it (terminal cards' shells included). The
 *  value is the ids of the nodes removed. Idempotent: a board already gone is a
 *  success with an empty list. */
export async function canvasDeleteBoard(
  boardId: number
): Promise<CanvasMutation<number[]>> {
  return getTransport().call("canvas_delete_board", { boardId })
}

/** One board's node set plus the (global) revision it was read at. A board
 *  that no longer exists rejects with `not_found`. */
export async function canvasListNodes(
  boardId: number
): Promise<CanvasSnapshot> {
  return getTransport().call("canvas_list_nodes", { boardId })
}

/** Place a node on a board. The board is its own argument rather than a field
 *  of `input`: the node menus build the input without knowing which board
 *  they are on, and the board view is what supplies it. */
export async function canvasCreateNode(
  boardId: number,
  input: CreateCanvasNodeInput
): Promise<CanvasMutation<CanvasNode>> {
  return getTransport().call("canvas_create_node", {
    input: { ...input, boardId },
  })
}

/** "Collect these conversations into a region": the region write, its member
 *  list and the deletion of the pinned cards it absorbed, as ONE transaction and
 *  ONE revision. Doing it as create + N × memberAdd + M × delete would spray a
 *  dozen events for one gesture and make every intermediate state observable. */
export async function canvasGroupIntoRegion(
  boardId: number,
  input: GroupIntoRegionInput
): Promise<CanvasMutation<GroupIntoRegionResult>> {
  return getTransport().call("canvas_group_into_region", {
    input: { ...input, boardId },
  })
}

export async function canvasUpdateNode(
  nodeId: number,
  patch: CanvasNodePatchInput
): Promise<CanvasMutation<CanvasNode>> {
  return getTransport().call("canvas_update_node", { nodeId, patch })
}

/** Batch position write (drag drop, auto-arrange): one revision bump, one
 *  event, however many nodes moved. The value echoes the moves as actually
 *  written — clamped, deleted-node ghosts dropped — apply THAT optimistically,
 *  not the request. */
export async function canvasMoveNodes(
  moves: CanvasNodeMovePayload[]
): Promise<CanvasMutation<CanvasNodeMovePayload[]>> {
  return getTransport().call("canvas_move_nodes", { moves })
}

/** Drag a member card out of a region onto open canvas. Custom regions MOVE
 *  the membership (stale retries reject as not_found); folder/agent regions
 *  COPY. One transaction, one event either way. */
export async function canvasDetachMember(
  regionId: number,
  conversationId: number,
  x: number,
  y: number
): Promise<CanvasMutation<CanvasNode>> {
  return getTransport().call("canvas_detach_member", {
    regionId,
    conversationId,
    x,
    y,
  })
}

export async function canvasDeleteNode(
  nodeId: number
): Promise<CanvasMutation<null>> {
  return getTransport().call("canvas_delete_node", { nodeId })
}

/** Delete a whole multi-selection in one transaction and one `pruned` event.
 *  The value is the ids ACTUALLY deleted (ghosts dropped) — apply that. */
export async function canvasDeleteNodes(
  nodeIds: number[]
): Promise<CanvasMutation<number[]>> {
  return getTransport().call("canvas_delete_nodes", { nodeIds })
}

export async function openFolder(path: string): Promise<FolderDetail> {
  return getTransport().call("open_folder", { path })
}

/** Open a file or directory in Visual Studio Code on the workspace host. */
export async function openInCode(path: string): Promise<void> {
  return getTransport().call("open_in_code", { path })
}

/**
 * Run a shell command detached on THIS desktop machine, even from a
 * remote-desktop window — hence the shell transport. `folderPath` (the folder's
 * path on its own host) and `remoteHost` reach the command as
 * `$CODEG_FOLDER_PATH` / `$CODEG_REMOTE_HOST`. `remoteHost` is non-null exactly
 * in a remote-desktop window (empty when its host's name can't be read): the
 * backend then treats `folderPath` as the remote server's, not this machine's.
 * It runs in `workingDir` when that is a directory on this machine, else in
 * the home directory. Desktop only.
 */
export async function runLocalCommand(
  command: string,
  folderPath: string,
  remoteHost: string | null,
  workingDir: string | null
): Promise<void> {
  return getShellTransport().call("run_local_command", {
    command,
    folderPath,
    remoteHost,
    workingDir,
  })
}

/**
 * Open a freshly created git worktree directory as a folder, recording the root
 * folder it descends from (`sourceFolderId` is the folder the worktree was
 * created from; the backend flattens to the root). Lets the worktree folder be
 * merged under its parent in the sidebar.
 */
export async function openWorktreeFolder(
  path: string,
  sourceFolderId: number
): Promise<FolderDetail> {
  return getTransport().call("open_worktree_folder", { path, sourceFolderId })
}

/**
 * Resolve where `branch` is checked out across the repo's worktrees. Returns the
 * canonical worktree path (or null if the branch isn't checked out anywhere) and
 * the registered folder id owning that path (or null for an external worktree).
 * Path matching is canonicalized on the host that runs git, so it is correct for
 * symlinked and remote-workspace paths the webview cannot resolve.
 */
export async function resolveWorktreeFolder(
  repoPath: string,
  branch: string
): Promise<WorktreeResolution> {
  return getTransport().call("resolve_worktree_folder", { repoPath, branch })
}

export async function openCommitWindow(folderId: number): Promise<void> {
  const locale = getCurrentEffectiveAppLocale()
  if (isDesktop()) {
    return getShellTransport().call("open_commit_window", {
      folderId,
      locale,
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  return openAppWindow(`commit-${folderId}`, () =>
    getTransport().call<{ path: string }>("open_commit_window", {
      folderId,
      locale,
    })
  )
}

/**
 * The Settings window's pages a caller can open by name. MCP, Skills and Skill
 * packs are not among them: they are sections of the workspace's Harness page
 * (`useOpenHarness`). Kept in step with `resolve_settings_route`
 * (`commands/windows.rs`) and the web `open_settings_window`
 * (`web/handlers/folders.rs`), where a name they do not know lands on
 * Appearance.
 */
export type SettingsSection =
  | "general"
  | "appearance"
  | "agents"
  | "collaboration"
  | "browser"
  | "computer-use"
  | "voice"
  | "version-control"
  | "shortcuts"
  | "system"
  | "remote-access"

interface OpenSettingsWindowOptions {
  /** The agent to open, on the agents page. */
  agentType?: AgentType | null
  /** The connection of that agent to open. */
  source?: AgentInstanceId | null
}

export async function openSettingsWindow(
  section?: SettingsSection,
  options?: OpenSettingsWindowOptions
): Promise<void> {
  const target = {
    section: section ?? null,
    agentType: options?.agentType ?? null,
    source: options?.source ?? null,
  }
  const locale = getCurrentEffectiveAppLocale()
  if (isDesktop()) {
    return getShellTransport().call("open_settings_window", {
      ...target,
      locale,
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  // The phone UI has no Settings window: its Settings tab opens the page.
  if (openInMobileSettings(target)) return
  // Web mode: open in new window
  return openAppWindow(`settings-${section ?? "general"}`, () =>
    getTransport().call<{ path: string }>("open_settings_window", {
      ...target,
      locale,
    })
  )
}

export interface OpenImportSessionsWindowOptions {
  /** Folder path the picker should scroll to and preselect once the scan
   *  completes (the sidebar folder context-menu entry passes its own path). */
  focusPath?: string | null
}

export async function openImportSessionsWindow(
  options?: OpenImportSessionsWindowOptions
): Promise<void> {
  const focusPath = options?.focusPath ?? null
  if (isDesktop()) {
    return getShellTransport().call("open_import_sessions_window", {
      focusPath,
      locale: getCurrentEffectiveAppLocale(),
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  return openAppWindow("import-sessions", () =>
    getTransport().call<{ path: string }>("open_import_sessions_window", {
      focusPath,
    })
  )
}

export async function openProjectBootWindow(source?: string): Promise<void> {
  if (isDesktop()) {
    return getShellTransport().call("open_project_boot_window", {
      source,
      locale: getCurrentEffectiveAppLocale(),
      remoteConnectionId: getActiveRemoteConnectionId(),
    })
  }
  if (typeof window !== "undefined") {
    openAppPath("/project-boot", "project-boot")
  }
}

// Cross-window handoff for the project launcher, which lives in its own
// window/tab and can't reach the workspace's React state directly. The
// backend upserts the folder and emits `folder://open-in-workspace` carrying
// the FolderDetail through the shared EventEmitter; the transport layer routes
// that to the right workspace window in every runtime (local Tauri bus, the
// server's WebSocket broadcaster for web, and the remote server's broadcaster
// for remote desktop), so only windows talking to this backend react. The
// workspace subscribes via WorkspaceOpenFolderListener.
export const FOLDER_OPEN_IN_WORKSPACE_EVENT = "folder://open-in-workspace"

export async function openFolderInWorkspace(
  path: string
): Promise<FolderDetail> {
  return getTransport().call("open_folder_in_workspace", { path })
}

export async function detectPackageManager(
  name: string
): Promise<PackageManagerInfo> {
  return getTransport().call("detect_package_manager", { name })
}

export async function createShadcnProject(params: {
  projectName: string
  template: string
  presetCode: string
  packageManager: string
  targetDir: string
}): Promise<string> {
  return getTransport().call("create_shadcn_project", {
    projectName: params.projectName,
    template: params.template,
    presetCode: params.presetCode,
    packageManager: params.packageManager,
    targetDir: params.targetDir,
  })
}

/**
 * Detect, per codeg-supported agent, whether the HyperFrames skills are already
 * installed globally. Cheap filesystem check, so no long timeout is needed.
 */
export async function detectHyperframesSkills(): Promise<
  HyperframesSkillAgent[]
> {
  return getTransport().call(
    "detect_hyperframes_skills",
    {},
    { timeoutMs: 30_000 }
  )
}

/**
 * Install the HyperFrames agent skills globally (symlinked) for the given
 * agents. Clones from GitHub, so allow a few minutes. Re-running is idempotent
 * (acts as an update for agents that already have the skills).
 */
export async function installHyperframesSkills(
  agents: string[]
): Promise<void> {
  await getTransport().call(
    "install_hyperframes_skills",
    { agents },
    { timeoutMs: 600_000 }
  )
}

export async function createHyperframesProject(params: {
  projectName: string
  example: string
  resolution: string
  packageManager: string
  targetDir: string
}): Promise<string> {
  return getTransport().call(
    "create_hyperframes_project",
    {
      projectName: params.projectName,
      example: params.example,
      resolution: params.resolution,
      packageManager: params.packageManager,
      targetDir: params.targetDir,
    },
    { timeoutMs: 600_000 }
  )
}

// Conversation CRUD commands

export async function createConversation(
  folderId: number,
  agentType: AgentType,
  title?: string,
  /** The source (`kind` or `kind@slug`) the draft's connection runs on,
   *  written with the row: its first prompt goes out only on that one. */
  agentInstance?: string | null
): Promise<number> {
  return getTransport().call("create_conversation", {
    folderId,
    agentType,
    title: title ?? null,
    agentInstance: agentInstance ?? null,
  })
}

/** What {@link createAskConversation} created, and where. */
export interface CreateAskConversationResult {
  conversationId: number
  folderId: number
  /** The conversation the ask was filed under — for an ask asked from another
   *  ask, that ask's own main conversation, not the one passed in. */
  parentConversationId: number
}

/**
 * Create an ask conversation ("ask about this selection") in `folderId` — the
 * folder its agent is running in — as a child of `parentConversationId`
 * (`kind: "ask"`), so the sidebar nests it under that conversation and its
 * Session Details lists it. Asking from inside an ask conversation links to
 * that one's main conversation.
 */
export async function createAskConversation(
  parentConversationId: number,
  folderId: number,
  agentType: AgentType,
  title?: string,
  /** The source the ask's connection runs on. */
  agentInstance?: string | null
): Promise<CreateAskConversationResult> {
  return getTransport().call("create_ask_conversation", {
    parentConversationId,
    folderId,
    agentType,
    title: title ?? null,
    agentInstance: agentInstance ?? null,
  })
}

/** The ask conversations of `parentConversationId`, newest first. */
export async function listAskConversations(
  parentConversationId: number
): Promise<DbConversationSummary[]> {
  return getTransport().call("list_ask_conversations", {
    parentConversationId,
  })
}

/** The check conversations of `parentConversationId` — the personal agent
 *  checking a message of it — newest first. */
export async function listCheckConversations(
  parentConversationId: number
): Promise<DbConversationSummary[]> {
  return getTransport().call("list_check_conversations", {
    parentConversationId,
  })
}

/** Turn an ask (or check) conversation into an ordinary one (it becomes a
 *  root of the sidebar). */
export async function detachAskConversation(
  conversationId: number
): Promise<void> {
  return getTransport().call("detach_ask_conversation", { conversationId })
}

/**
 * Create a folderless "chat mode" conversation. The backend lazily creates a
 * dated per-conversation scratch dir and a dedicated hidden chat folder
 * backing it, then the conversation. Returns the new conversation id plus that
 * folder so the caller can seed `allFolders` (cwd / active-folder) immediately.
 */
export async function createChatConversation(
  agentType: AgentType,
  title?: string,
  // Reuse a scratch dir already minted by `createChatDir` (eager connect) so the
  // ACP cwd never moves across the first send; omit to let the backend mint one.
  existingDir?: string,
  /** The source the draft's connection runs on. */
  agentInstance?: string | null
): Promise<CreateChatConversationResult> {
  return getTransport().call("create_chat_conversation", {
    agentType,
    title: title ?? null,
    existingDir: existingDir ?? null,
    agentInstance: agentInstance ?? null,
  })
}

/**
 * Eagerly create a chat-mode scratch directory (filesystem only — no DB rows)
 * and return its path, so a chat draft can connect ACP at a real cwd the instant
 * "no-folder mode" is selected, before any first prompt.
 */
export async function createChatDir(): Promise<CreateChatDirResult> {
  return getTransport().call("create_chat_dir", {})
}

export async function updateConversationStatus(
  conversationId: number,
  status: string
): Promise<void> {
  return getTransport().call("update_conversation_status", {
    conversationId,
    status,
  })
}

export async function updateConversationTitle(
  conversationId: number,
  title: string
): Promise<void> {
  return getTransport().call("update_conversation_title", {
    conversationId,
    title,
  })
}

export async function updateConversationPinned(
  conversationId: number,
  pinned: boolean
): Promise<void> {
  return getTransport().call("update_conversation_pinned", {
    conversationId,
    pinned,
  })
}

/** The phone UI's inbox, as `inbox://changed` publishes it. */
export async function getInboxSummary(): Promise<InboxSummary> {
  return getTransport().call("get_inbox_summary")
}

/** The user saw the turn that ended at `seenTurnEndedAt` (the summary's
 *  `turn_ended_at` as shown): move the read watermark up to it. A late or
 *  repeated report is a no-op; a move is broadcast as a `read` change. */
export async function markConversationRead(
  conversationId: number,
  seenTurnEndedAt: number
): Promise<void> {
  return getTransport().call("mark_conversation_read", {
    conversationId,
    seenTurnEndedAt,
  })
}

/** The path of the agent's own worktree, when it stays because something in it
 *  was changed. */
export async function deleteConversation(
  conversationId: number
): Promise<string | null> {
  return getTransport().call("delete_conversation", { conversationId })
}

/** The tree of agents a conversation is in; `null` when it is in none. */
export async function getCollabTree(
  conversationId: number
): Promise<CollabTree | null> {
  return getTransport().call("get_collab_tree", { conversationId })
}

export async function getCollabAtWork(): Promise<CollabAtWork> {
  return getTransport().call("get_collab_at_work")
}

/** Stop an agent another one started, open or not, with those under it. */
export async function stopCollabAgent(conversationId: number): Promise<void> {
  return getTransport().call("stop_collab_agent", { conversationId })
}

/**
 * Move conversations to another open project folder. From the next message on
 * the agent works in the target folder; the history is untouched. Each
 * conversation is judged on its own — see {@link MoveConversationsResult} —
 * and the call rejects only for an invalid target.
 */
export async function moveConversations(
  conversationIds: number[],
  targetFolderId: number
): Promise<MoveConversationsResult> {
  return getTransport().call("move_conversations", {
    conversationIds,
    targetFolderId,
  })
}

// Folder command management

export async function listFolderCommands(
  folderId: number
): Promise<FolderCommand[]> {
  // `includeLocal` tells the host this client knows `run_local`; it withholds
  // such commands from older clients, which would run them in its terminal.
  return getTransport().call("list_folder_commands", {
    folderId,
    includeLocal: true,
  })
}

export async function createFolderCommand(
  folderId: number,
  name: string,
  command: string,
  runLocal: boolean
): Promise<FolderCommand> {
  return getTransport().call("create_folder_command", {
    folderId,
    name,
    command,
    runLocal,
  })
}

export async function updateFolderCommand(
  id: number,
  name?: string,
  command?: string,
  sortOrder?: number,
  runLocal?: boolean
): Promise<FolderCommand> {
  return getTransport().call("update_folder_command", {
    id,
    name: name ?? null,
    command: command ?? null,
    sortOrder: sortOrder ?? null,
    runLocal: runLocal ?? null,
    includeLocal: true,
  })
}

export async function deleteFolderCommand(id: number): Promise<void> {
  return getTransport().call("delete_folder_command", { id })
}

export async function reorderFolderCommands(
  folderId: number,
  ids: number[]
): Promise<void> {
  return getTransport().call("reorder_folder_commands", { folderId, ids })
}

export async function bootstrapFolderCommandsFromPackageJson(
  folderId: number,
  folderPath: string
): Promise<FolderCommand[]> {
  return getTransport().call("bootstrap_folder_commands_from_package_json", {
    folderId,
    folderPath,
    includeLocal: true,
  })
}

// Quick message management

export async function quickMessagesList(): Promise<QuickMessage[]> {
  return getTransport().call("quick_messages_list")
}

export async function quickMessagesCreate(params: {
  title: string
  content: string
}): Promise<QuickMessage> {
  return getTransport().call("quick_messages_create", {
    title: params.title,
    content: params.content,
  })
}

export async function quickMessagesUpdate(params: {
  id: number
  title?: string
  content?: string
}): Promise<QuickMessage> {
  return getTransport().call("quick_messages_update", {
    id: params.id,
    title: params.title ?? null,
    content: params.content ?? null,
  })
}

export async function quickMessagesDelete(id: number): Promise<void> {
  return getTransport().call("quick_messages_delete", { id })
}

export async function quickMessagesReorder(ids: number[]): Promise<void> {
  return getTransport().call("quick_messages_reorder", { ids })
}

// Token usage dashboard

export async function tokenUsageReport(
  filter: TokenUsageFilter
): Promise<TokenUsageReport> {
  return getTransport().call("token_usage_report", { filter })
}

export async function tokenUsageFacets(): Promise<TokenUsageFacets> {
  return getTransport().call("token_usage_facets")
}

export async function tokenUsageStatus(): Promise<TokenUsageSyncStatus> {
  return getTransport().call("token_usage_status")
}

/** `full` drops every stored fact and re-parses every transcript — the escape
 *  hatch for a session file the agent's own CLI grew behind codeg's back. */
export async function tokenUsageSync(
  mode: "incremental" | "full" = "incremental"
): Promise<TokenUsageSyncResult> {
  return getTransport().call("token_usage_sync", { mode })
}

// Usage limits

/** What the limits page draws; reads no vendor. */
export async function usageLimitsSnapshot(): Promise<UsageLimitsSnapshot> {
  return getTransport().call("usage_limits_snapshot")
}

/** Read the due reports (or only `ids`) in the background; answers with the
 *  state the reads start from, then `usage-limits://updated` as each ends.
 *  `manual` skips only the schedule, never a wait. */
export async function usageLimitsRefresh(
  options: { ids?: string[]; manual?: boolean } = {}
): Promise<UsageLimitsSnapshot> {
  return getTransport().call("usage_limits_refresh", {
    ids: options.ids ?? null,
    manual: options.manual ?? false,
  })
}

export async function usageLimitsSaveSettings(
  settings: UsageLimitsSettings
): Promise<UsageLimitsSnapshot> {
  return getTransport().call("usage_limits_save_settings", { settings })
}

// Automations

export async function automationList(): Promise<Automation[]> {
  return getTransport().call("automation_list")
}

export async function automationGet(id: number): Promise<Automation> {
  return getTransport().call("automation_get", { id })
}

export async function automationRuns(
  automationId: number,
  limit = 100
): Promise<AutomationRun[]> {
  return getTransport().call("automation_runs", { automationId, limit })
}

export async function automationCreate(
  draft: AutomationDraft
): Promise<Automation> {
  return getTransport().call("automation_create", { draft })
}

export async function automationUpdate(
  id: number,
  draft: AutomationDraft
): Promise<Automation> {
  return getTransport().call("automation_update", { id, draft })
}

export async function automationSetEnabled(
  id: number,
  enabled: boolean
): Promise<Automation> {
  return getTransport().call("automation_set_enabled", { id, enabled })
}

export async function automationDelete(id: number): Promise<void> {
  return getTransport().call("automation_delete", { id })
}

export async function automationMarkSeen(): Promise<void> {
  return getTransport().call("automation_mark_seen")
}

/** Authoritative "next run" preview — same evaluator as the scheduler. Returns
 *  an ISO timestamp, or null if the cron has no future occurrence. */
export async function automationComputeNextRun(
  cron: string,
  timezone: string
): Promise<string | null> {
  return getTransport().call("automation_compute_next_run", { cron, timezone })
}

/** Fire an automation immediately, bypassing its schedule. Returns the run id. */
export async function automationRunNow(automationId: number): Promise<number> {
  return getTransport().call("automation_run_now", { automationId })
}

/** Cancel an in-flight (or clear a wedged) run. */
export async function automationCancelRun(runId: number): Promise<void> {
  return getTransport().call("automation_cancel_run", { runId })
}

// Work tasks

/** With `ids`, only those tasks: one asked for and not returned is gone from
 *  the list. A server from before `ids` returns the whole list. */
export async function workTaskList(
  folderId?: number | null,
  ids?: readonly number[]
): Promise<WorkTask[]> {
  return getTransport().call("work_task_list", {
    folderId: folderId ?? null,
    ...(ids ? { ids } : {}),
  })
}

export async function workTaskGet(id: number): Promise<WorkTask> {
  return getTransport().call("work_task_get", { id })
}

export async function workTaskEvents(
  taskId: number,
  limit = 500
): Promise<WorkTaskEvent[]> {
  return getTransport().call("work_task_events", { taskId, limit })
}

/**
 * Drop an uploaded image's base64 from a task's blocks in every mode where the
 * call leaves through an HTTP body, the same rule (and the same helper) a chat
 * send follows: the bytes already live in the uploads dir, and the engine's
 * dispatch re-inlines them from the uri (`acp::prompt_hydration`) when the task
 * eventually runs.
 */
function stripUploadedTaskBlocks(
  blocks: PromptInputBlock[] | null | undefined
): PromptInputBlock[] {
  if (!blocks || blocks.length === 0) return []
  return stripUploadedImagePayloads(
    blocks,
    !isDesktop() || getActiveRemoteConnectionId() !== null
  )
}

export async function workTaskCreate(draft: WorkTaskDraft): Promise<WorkTask> {
  return getTransport().call("work_task_create", {
    draft: { ...draft, config: stripUploadedTaskConfig(draft.config) },
  })
}

/** {@link stripUploadedTaskBlocks} over a whole task config. */
function stripUploadedTaskConfig(config: WorkTaskConfig): WorkTaskConfig {
  return {
    ...config,
    prompt_blocks: stripUploadedTaskBlocks(config.prompt_blocks),
  }
}

export async function workTaskUpdate(
  id: number,
  draft: WorkTaskDraft,
  /** How the server treats the selector tuple (codeg#1179): untouched keeps
   *  the CURRENT row's, reset re-resolves the folder's task settings now.
   *  Older servers ignore both and apply the draft as sent. */
  flags?: {
    selectionUntouched?: boolean
    selectionReset?: boolean
    /** Only the selector tuple changes; refused if the task's title, folder
     *  or brief moved since the dialog opened. */
    selectorOnly?: boolean
  }
): Promise<WorkTask> {
  return getTransport().call("work_task_update", {
    id,
    draft: { ...draft, config: stripUploadedTaskConfig(draft.config) },
    selectionUntouched: flags?.selectionUntouched ?? false,
    selectionReset: flags?.selectionReset ?? false,
    selectorOnly: flags?.selectorOnly ?? false,
  })
}

/** Persist the pending column's drag order (index → sort_order). */
export async function workTaskReorder(
  folderId: number,
  orderedIds: number[]
): Promise<void> {
  return getTransport().call("work_task_reorder", { folderId, orderedIds })
}

export async function workTaskDelete(
  id: number,
  deleteWorktree = false
): Promise<void> {
  return getTransport().call("work_task_delete", { id, deleteWorktree })
}

export async function workTaskStart(id: number): Promise<void> {
  return getTransport().call("work_task_start", { id })
}

/**
 * failed → queued. `note` (optional) reaches the retry prompt, and `blocks`
 * carries whatever the note box attached out of band (images, pasted bytes) —
 * stripped of uploaded payloads on the way out, exactly like a chat send.
 */
export async function workTaskRetry(
  id: number,
  note?: string | null,
  blocks?: PromptInputBlock[] | null,
  allowDuplicateSource?: boolean
): Promise<void> {
  return getTransport().call("work_task_retry", {
    id,
    note: note ?? null,
    blocks: stripUploadedTaskBlocks(blocks),
    allowDuplicateSource: allowDuplicateSource ?? false,
  })
}

/**
 * canceled → todo (back onto the board; started again explicitly). `note`
 * (optional) reaches the next run's prompt — a cancel usually had a reason.
 * `continueSession` makes that run resume the canceled session instead of
 * starting over in a new one.
 */
export async function workTaskRequeue(
  id: number,
  note?: string | null,
  blocks?: PromptInputBlock[] | null,
  allowDuplicateSource?: boolean,
  continueSession?: boolean
): Promise<void> {
  return getTransport().call("work_task_requeue", {
    id,
    note: note ?? null,
    blocks: stripUploadedTaskBlocks(blocks),
    allowDuplicateSource: allowDuplicateSource ?? false,
    continueSession: continueSession ?? false,
  })
}

/**
 * Plan when a to-do task starts (`scheduledAt` is an ISO instant; `null`
 * clears the plan). The engine claims it at that time exactly as if the start
 * button had been pressed — the folder's concurrency limit still applies.
 */
export async function workTaskSchedule(
  id: number,
  scheduledAt: string | null
): Promise<void> {
  return getTransport().call("work_task_schedule", { id, scheduledAt })
}

/**
 * Follow up on a reviewed task. `intent` picks the framing the agent receives
 * (see `lib/task-follow-up`); omitted means `revise`.
 */
export async function workTaskReturn(
  id: number,
  feedback: string,
  intent?: FollowUpIntent,
  blocks?: PromptInputBlock[] | null
): Promise<void> {
  return getTransport().call("work_task_return", {
    id,
    feedback,
    intent: intent ?? null,
    blocks: stripUploadedTaskBlocks(blocks),
  })
}

/**
 * Stop a task. `reason` (optional) is the user's own note about why — it lands
 * on the `canceled` entry of the progress timeline and is never replayed into
 * a later run's prompt (a requeue carries its own note for that).
 *
 * `deleteWorktree` takes the checkout along once the stop lands — best-effort,
 * so a removal that fails leaves a retryable `cleanup_state` on the card and
 * the task is canceled either way. It also deletes the work branch, which is
 * why the dialog leaves the box unchecked by default.
 */
export async function workTaskCancel(
  id: number,
  reason?: string | null,
  deleteWorktree = false,
  /** The run the asking dialog showed: one run again since is left running.
   *  Omitted: whatever runs now. */
  expectRunSeq?: number
): Promise<void> {
  return getTransport().call("work_task_cancel", {
    id,
    reason: reason ?? null,
    deleteWorktree,
    ...(expectRunSeq === undefined ? {} : { expectRunSeq }),
  })
}

/** Dispatch the agent-driven merge (`message: null` = the agent writes the
 *  commit message itself); the outcome rides `task://changed` events.
 *  Resolves `true` when the merge was QUEUED behind another landing of the same
 *  project instead of started — merges are serial per project, so a second
 *  acceptance takes a place in line rather than failing. */
export async function workTaskMerge(
  id: number,
  message: string | null,
  deleteWorktree: boolean,
  instructions: string | null = null,
  /** The run the asking dialog showed: a task run again since is refused.
   *  Omitted: the run in review now. */
  expectRunSeq?: number
): Promise<boolean> {
  return getTransport().call("work_task_merge", {
    id,
    message,
    deleteWorktree,
    instructions,
    ...(expectRunSeq === undefined ? {} : { expectRunSeq }),
  })
}

/** Accept a reviewed task by delivering it to a forge: an issue's task — or a
 *  task with no forge provenance, on its project's `origin` — publishes its
 *  branch and opens (or adopts) a pull request; a pull request's task pushes
 *  onto that pull request's own branch, and so does a task whose earlier
 *  delivery opened one it stayed in review after (`title`/`draft` are ignored
 *  there — nothing is created). Resolves with the pull request URL.
 *
 *  Unlike the merge dispatch this awaits the WHOLE operation — no agent runs,
 *  just a push and two REST calls — so a rejection is the real reason and the
 *  task is already back in review by the time it surfaces.
 *
 *  `markDone` finishes the task; `false` keeps it in review with the pull
 *  request recorded, for another round on the same branch.
 *
 *  `deleteWorktree` takes the checkout along once a delivery that finishes
 *  the task lands — the same offer the merge and complete acceptances make.
 *  It rides on the delivery: a removal that fails leaves a retryable cleanup
 *  mark on the card and this call still resolves with the URL. */
export async function workTaskDeliverPr(
  id: number,
  prTitle: string | null,
  draft: boolean,
  deleteWorktree: boolean,
  markDone: boolean,
  /** Which issues the pull request closes — a task made from several related
   *  issues only, and only before its first delivery fixed the list. Omitted
   *  (`undefined`) for every other delivery. */
  closes?: number[],
  /** Commit what the worktree holds uncommitted, with this message, before
   *  the push (see `workTaskUncommittedFiles`). Omitted, a dirty worktree is
   *  refused. */
  commitMessage?: string,
  /** The run the asking dialog showed: a task run again since is refused.
   *  Omitted: the run in review now. */
  expectRunSeq?: number,
  /** The description of a pull request this delivery opens, as the user
   *  approved it; codeg's closing references and provenance follow it.
   *  Omitted (or blank): only those, as every delivery always had. */
  prBody?: string
): Promise<string> {
  return getTransport().call("work_task_deliver_pr", {
    id,
    prTitle,
    draft,
    deleteWorktree,
    markDone,
    ...(closes === undefined ? {} : { closes }),
    ...(commitMessage === undefined ? {} : { commitMessage }),
    ...(expectRunSeq === undefined ? {} : { expectRunSeq }),
    ...(prBody === undefined ? {} : { prBody }),
  })
}

/**
 * Have an agent write the title and description of the pull request a task's
 * delivery opens, from the task, the issues it came from, its rounds and its
 * diff. Runs as long as the agent takes, like `gitGenerateCommitMessage`;
 * stop it with `workTaskGeneratePrTextCancel(requestId)`. Nothing is stored:
 * the answer is the dialog's to show and the user's to deliver.
 */
export async function workTaskGeneratePrText(params: {
  requestId: string
  taskId: number
  expectRunSeq: number | null
  /** The issues ticked in the dialog, while the task's closing list is not
   *  fixed yet. */
  closes: number[] | null
  /** The delivery will commit the worktree's leftovers too. */
  includeUncommitted: boolean
  draft: boolean
  titleHint: string | null
  bodyHint: string | null
}): Promise<GeneratedPrText> {
  return getTransport().call(
    "work_task_generate_pr_text",
    {
      requestId: params.requestId,
      taskId: params.taskId,
      expectRunSeq: params.expectRunSeq,
      closes: params.closes,
      includeUncommitted: params.includeUncommitted,
      draft: params.draft,
      titleHint: params.titleHint,
      bodyHint: params.bodyHint,
    },
    { timeoutMs: 30 * 60_000 }
  )
}

/** Stop the generation started under `requestId` (a no-op once it ended). */
export async function workTaskGeneratePrTextCancel(
  requestId: string
): Promise<void> {
  return getTransport().call("work_task_generate_pr_text_cancel", {
    requestId,
  })
}

/** A project folder's own pull request text settings — `null` while it
 *  follows the global ones — or with `folderId` null the global settings. */
export async function getPrTextSettings(
  folderId: number | null
): Promise<PrTextSettings | null> {
  return getTransport().call("get_pr_text_settings", { folderId })
}

/** Save a project folder's own settings, or with `folderId` null the global
 *  ones. */
export async function setPrTextSettings(
  folderId: number | null,
  settings: PrTextSettings
): Promise<PrTextSettings> {
  return getTransport().call("set_pr_text_settings", { folderId, settings })
}

/** Drop a project folder's own settings: it follows the global ones again. */
export async function deletePrTextSettings(folderId: number): Promise<void> {
  return getTransport().call("delete_pr_text_settings", { folderId })
}

/** Stop waiting for the background work a running task's agent left going
 *  and settle the task now; whatever is still running is stopped with it. */
export async function workTaskStopBackgroundWait(id: number): Promise<void> {
  return getTransport().call("work_task_stop_background_wait", { id })
}

/**
 * Send guidance ("引导") to a running task's agent, into the task's own live
 * session, at once — no cancel and re-queue. The agent gets it in its current
 * turn when it can take it there, otherwise the turn is stopped and it goes
 * out as a new one; the task keeps running either way. Resolves once it went
 * out, to how. `blocks` are the composer's out-of-band attachments (images,
 * pasted bytes).
 */
export async function workTaskGuide(
  id: number,
  text: string,
  blocks?: PromptInputBlock[] | null,
  /** The run it was written for: a task run again since is refused. */
  expectRunSeq?: number
): Promise<WorkTaskGuideDelivery> {
  return getTransport().call("work_task_guide", {
    id,
    text,
    blocks: stripUploadedTaskBlocks(blocks),
    ...(expectRunSeq === undefined ? {} : { expectRunSeq }),
  })
}

/**
 * Add a note for the next run of a task waiting to run again (to do / queued)
 * — guidance that found the run over and the task re-queued. The next launch
 * gives it to the agent after the note the task was re-queued with.
 */
export async function workTaskAddNote(
  id: number,
  text: string,
  blocks?: PromptInputBlock[] | null
): Promise<void> {
  return getTransport().call("work_task_add_note", {
    id,
    text,
    blocks: stripUploadedTaskBlocks(blocks),
  })
}

/** Withdraw a merge waiting in the project's queue; the task stays in review. */
export async function workTaskMergeUnqueue(id: number): Promise<void> {
  return getTransport().call("work_task_merge_unqueue", { id })
}

/** Finish a reviewed task that has nothing to merge (review → done), taking
 *  its worktree with it when asked. Refused if the worktree changed after all. */
export async function workTaskComplete(
  id: number,
  deleteWorktree: boolean
): Promise<void> {
  return getTransport().call("work_task_complete", { id, deleteWorktree })
}

export async function workTaskArchive(
  id: number,
  archived: boolean
): Promise<void> {
  return getTransport().call("work_task_archive", { id, archived })
}

/** Put a reviewed / failed task aside to handle later ("以后处理" — it waits
 *  under Done), or bring it back to "needs you". No status change: a follow-up,
 *  retry or merge picks a deferred task back up on its own. */
export async function workTaskDefer(
  id: number,
  deferred: boolean
): Promise<void> {
  return getTransport().call("work_task_defer", { id, deferred })
}

/**
 * The answer about a forge-sourced task's thread comment, given while
 * accepting it: whether it is posted when the task finishes, and the reply it
 * carries per item number (blank or missing = the outcome line alone). Only
 * while the task is in review in generation `runSeq` — the one the dialog
 * showed; call it before the acceptance itself, which it then binds to that
 * generation (refused once the task ran again).
 */
export async function workTaskSetWriteback(
  id: number,
  runSeq: number,
  writeback: boolean,
  drafts: Record<number, string>
): Promise<void> {
  return getTransport().call("work_task_set_writeback", {
    id,
    runSeq,
    writeback,
    drafts,
  })
}

/** Remove the task's worktree + branch (also retries a failed cleanup). */
export async function workTaskCleanup(id: number): Promise<void> {
  return getTransport().call("work_task_cleanup", { id })
}

/** Unified diff of the worktree vs the task's recorded base. */
export async function workTaskDiff(
  id: number,
  file?: string | null
): Promise<string> {
  return getTransport().call("work_task_diff", { id, file: file ?? null })
}

export async function workTaskChangedFiles(
  id: number
): Promise<WorkTaskChangedFile[]> {
  return getTransport().call("work_task_changed_files", { id })
}

/** What the task's worktree holds uncommitted — the files a delivery would
 *  commit before pushing. */
export async function workTaskUncommittedFiles(
  id: number
): Promise<WorkTaskUncommittedFile[]> {
  return getTransport().call("work_task_uncommitted_files", { id })
}

/** Effective settings after the folder → global → built-in fallback — what
 *  the engine will actually use for this folder. */
export async function workTaskSettingsEffective(
  folderId: number
): Promise<WorkTaskFolderSettings> {
  return getTransport().call("work_task_settings_effective", { folderId })
}

export async function workTaskSettingsGet(
  folderId: number
): Promise<WorkTaskFolderSettings> {
  return getTransport().call("work_task_settings_get", { folderId })
}

/** The folder's own settings row, or null when it follows the global
 *  defaults — how the settings dialog tells the two apart. */
export async function workTaskSettingsGetOwn(
  folderId: number
): Promise<WorkTaskFolderSettings | null> {
  return getTransport().call("work_task_settings_get_own", { folderId })
}

export async function workTaskSettingsSet(
  folderId: number,
  settings: WorkTaskFolderSettings
): Promise<void> {
  return getTransport().call("work_task_settings_set", { folderId, settings })
}

/** Drop the folder's own settings row — it reverts to the global defaults. */
export async function workTaskSettingsDelete(folderId: number): Promise<void> {
  return getTransport().call("work_task_settings_delete", { folderId })
}

export async function workTaskTemplateList(): Promise<WorkTaskTemplate[]> {
  return getTransport().call("work_task_template_list", {})
}

/** Upsert by exact name: an existing template of the same name is replaced. */
export async function workTaskTemplateSave(draft: {
  name: string
  title: string
  config: WorkTaskConfig
}): Promise<WorkTaskTemplate> {
  return getTransport().call("work_task_template_save", {
    draft: { ...draft, config: stripUploadedTaskConfig(draft.config) },
  })
}

export async function workTaskTemplateDelete(id: number): Promise<void> {
  return getTransport().call("work_task_template_delete", { id })
}

// Directory browser (for web/server mode)

export async function getHomeDirectory(): Promise<string> {
  return getTransport().call("get_home_directory")
}

export async function listDirectoryEntries(
  path: string
): Promise<DirectoryEntry[]> {
  return getTransport().call("list_directory_entries", { path })
}

/**
 * Create the folder `name` directly inside `parentPath`, on the host that owns
 * the filesystem the directory browser walks, and resolve to its path. One
 * level only, and an existing entry of that name is an error, never reused.
 */
export async function createDirectory(
  parentPath: string,
  name: string
): Promise<string> {
  return getTransport().call("create_directory", { parentPath, name })
}

export async function listDirectoryWithFiles(
  path: string
): Promise<DirectoryItem[]> {
  return getTransport().call("list_directory_with_files", { path })
}

// Hard ceiling for a single attachment, kept in lockstep with the server's
// `UPLOAD_MAX_BYTES` (`web/handlers/files.rs`, mirrored in
// `commands/remote_proxy.rs`). Sized to match the desktop drag-drop image
// limit (`DRAG_DROP_IMAGE_MAX_BYTES`) so the same screenshot attaches in
// every mode; oversize is rejected up front with a visible toast.
export const UPLOAD_MAX_BYTES = 20 * 1024 * 1024

// `btoa` only accepts a binary string, and `String.fromCharCode(...bytes)`
// hits the call-stack limit somewhere around a few hundred KB. Chunk the
// buffer so an upload at the full `UPLOAD_MAX_BYTES` encodes without
// blowing the stack.
function arrayBufferToBase64(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf)
  let binary = ""
  const chunkSize = 0x8000
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, i + chunkSize) as unknown as number[]
    binary += String.fromCharCode.apply(null, slice)
  }
  return btoa(binary)
}

// i18n_key values the Rust upload layer stamps via `with_i18n` and that
// the frontend branches on. MUST stay in lockstep with the Rust
// constants `UPLOAD_I18N_KEY_TOO_LARGE` / `UPLOAD_I18N_KEY_NOT_A_FILE`
// in `src-tauri/src/app_error.rs`. If either side renames the literal,
// the Rust unit test
// `commands::remote_proxy::tests::upload_i18n_keys_have_expected_values`
// fails — that's the CI tripwire keeping the two languages aligned.
export const UPLOAD_I18N_KEY_TOO_LARGE = "errors.upload.tooLarge"
export const UPLOAD_I18N_KEY_NOT_A_FILE = "errors.upload.notAFile"
export const UPLOAD_I18N_KEY_QUOTA_EXCEEDED = "errors.upload.quotaExceeded"

// Structured error thrown by the upload functions when an attachment
// would be empty (0 bytes). Callers should recognize it and silently
// skip — attaching a zero-byte ResourceLink would be a no-op for the
// agent and a confusing chip in the UI. Modeled as a real `Error`
// subclass so it carries a proper stack trace through async pipelines
// (a bare object literal would lose that), and so existing `instanceof
// Error` catch-rendering in the UI doesn't see an undefined `message`.
//
// The `code` field is preserved for the legacy duck-type check path —
// any callers still inspecting `.code === UPLOAD_ERROR_EMPTY` continue
// to work, but new code should rely on `isEmptyAttachmentError` or
// `instanceof EmptyAttachmentError`.
export const UPLOAD_ERROR_EMPTY = "attachment_empty"

export class EmptyAttachmentError extends Error {
  readonly code = UPLOAD_ERROR_EMPTY
  readonly fileName: string

  constructor(fileName: string) {
    super(`Empty file skipped: ${fileName}`)
    this.name = "EmptyAttachmentError"
    this.fileName = fileName
  }
}

export function isEmptyAttachmentError(err: unknown): boolean {
  if (err instanceof EmptyAttachmentError) return true
  // Tolerate the older bare-object shape so anything thrown through an
  // IPC boundary (which strips the class identity) still gets caught.
  return (
    typeof err === "object" &&
    err !== null &&
    "code" in err &&
    (err as { code?: string }).code === UPLOAD_ERROR_EMPTY
  )
}

// An upload handed to the relay Shell (see `shellUpload`), its answer read the
// way the direct upload reads its own: a 401 raises the same dialog, another
// failure throws the backend's error body, success parses as JSON.
async function relayUploadJson<T>(request: ShellUploadRequest): Promise<T> {
  const res = await shellUpload(request)
  if (res.status === 401) {
    notifyWebUnauthorized(
      unauthorizedSource(res.headers.get("www-authenticate"))
    )
    throw new Error("Unauthorized")
  }
  if (res.status < 200 || res.status >= 300) {
    let err: unknown
    try {
      err = JSON.parse(res.body) as unknown
    } catch {
      err = { code: "network_error", message: `HTTP ${res.status}` }
    }
    throw err
  }
  return JSON.parse(res.body) as T
}

// Upload a single attachment to the server.
//
// Web mode: streams the file via multipart/form-data to the same origin the
// page was served from. Desktop + remote workspace: routes through the Rust
// `remote_upload_attachment` command, because the webview's `fetch` can't
// hit a plain `http://` remote (mixed-content rules block secure-context
// requests). Local desktop: there is no server, so `save_pasted_attachment`
// keeps the bytes in this machine's own uploads directory. Returns the
// absolute path so the caller can attach it as a `file://` ResourceLink —
// identical shape on every transport.
export async function uploadAttachment(
  file: File,
  sessionId?: string | null
): Promise<UploadAttachmentResult> {
  if (file.size === 0) {
    // Skip empty files at the entry — both the web and remote-desktop
    // transports would otherwise dutifully POST a zero-byte multipart part
    // (the server records it under `~/.codeg/uploads/<bucket>/...`), and
    // we'd attach a ResourceLink to an empty file. Throw the sentinel and
    // let the pool's catch block log + continue.
    throw new EmptyAttachmentError(file.name)
  }
  const remoteId = getActiveRemoteConnectionId()
  if (isDesktop() && remoteId !== null) {
    const buf = await file.arrayBuffer()
    // `getShellTransport()` resolves to the local Tauri transport even when
    // a `RemoteDesktopTransport` is configured — we deliberately want the
    // local IPC here, not the proxy, because `remote_upload_attachment`
    // lives on this desktop binary.
    return getShellTransport().call<UploadAttachmentResult>(
      "remote_upload_attachment",
      {
        connectionId: remoteId,
        fileName: file.name,
        mimeType: file.type || null,
        sessionId: sessionId ?? null,
        dataBase64: arrayBufferToBase64(buf),
      }
    )
  }
  if (isDesktop()) {
    const buf = await file.arrayBuffer()
    return getShellTransport().call<UploadAttachmentResult>(
      "save_pasted_attachment",
      {
        fileName: file.name,
        mimeType: file.type || null,
        sessionId: sessionId ?? null,
        dataBase64: arrayBufferToBase64(buf),
      }
    )
  }

  if (isRelayEmbedded()) {
    // Inside the relay Shell: the Shell streams the file through its tunnel.
    // The backend takes `session_id` before or after the file.
    return relayUploadJson<UploadAttachmentResult>({
      path: "/api/upload_attachment",
      fields: sessionId ? [["session_id", sessionId]] : [],
      files: [{ field: "file", file }],
    })
  }

  const token = getCodegToken()
  const form = new FormData()
  form.append("file", file, file.name)
  if (sessionId) form.append("session_id", sessionId)

  const res = await fetch(`${window.location.origin}/api/upload_attachment`, {
    method: "POST",
    headers: codegAuthHeaders(token),
    body: form,
  })
  if (res.status === 401) {
    notifyWebUnauthorized(
      unauthorizedSource(res.headers.get("www-authenticate"))
    )
    throw new Error("Unauthorized")
  }
  if (!res.ok) {
    const err = await res.json().catch(() => ({
      code: "network_error",
      message: `HTTP ${res.status}`,
    }))
    throw err
  }
  return res.json()
}

// Upload a file picked from the desktop machine's filesystem to the remote
// codeg-server bound to the current window. The Tauri-native drag-drop event
// hands us OS paths (not `File` objects), so we read the bytes via Rust,
// then reuse the same `remote_upload_attachment` channel. Only callable from
// a window that has a remote workspace attached; non-remote callers should
// continue to use `appendResourceAttachments` with the local path directly.
export async function uploadLocalPathToRemote(
  path: string,
  sessionId?: string | null
): Promise<UploadAttachmentResult> {
  const remoteId = getActiveRemoteConnectionId()
  if (remoteId === null) {
    throw new Error(
      "uploadLocalPathToRemote requires an active remote workspace"
    )
  }
  const shell = getShellTransport()
  const file = await shell.call<{
    fileName: string
    mimeType: string | null
    size: number
    dataBase64: string
  }>("read_local_file_for_upload", { path })
  if (file.size === 0) {
    // Mirror the `uploadAttachment` empty-file guard. The Rust side
    // already read the bytes, so we've paid the cost — drop on the
    // floor here rather than send a zero-byte multipart upstream.
    throw new EmptyAttachmentError(file.fileName)
  }
  return shell.call<UploadAttachmentResult>("remote_upload_attachment", {
    connectionId: remoteId,
    fileName: file.fileName,
    mimeType: file.mimeType,
    sessionId: sessionId ?? null,
    dataBase64: file.dataBase64,
  })
}

// ─── Workspace file upload / download ───
//
// Issue #179: in server mode the user has no native file dialog, so the
// file-tree context menu offers explicit upload + download actions
// against these endpoints. The local desktop build (no remote) uses OS
// dialogs instead, so these helpers throw there. A remote-desktop
// window is a Tauri runtime but its file ops must target the remote
// host — it goes through the `remote_*_workspace_*` proxy commands.

export interface UploadWorkspaceFileResult {
  path: string
  name: string
  size: number
}

/**
 * Returns true when the current window can drive these helpers. Both
 * pure-web mode and remote-desktop mode qualify; only a local-desktop
 * Tauri window (no remote binding) is rejected, because it has its own
 * native file dialogs and these helpers would just be the wrong tool.
 */
export function isWorkspaceFileApiAvailable(): boolean {
  return !isDesktop() || isRemoteDesktopMode()
}

function assertWorkspaceFileApiAvailable(action: string): void {
  if (!isWorkspaceFileApiAvailable()) {
    throw new Error(
      `${action} is not available in local desktop mode; use the OS file dialogs instead.`
    )
  }
}

async function workspaceFileFetch(
  endpoint: string,
  body: BodyInit,
  isMultipart: boolean
): Promise<Response> {
  const token = getCodegToken()
  const headers = codegAuthHeaders(token)
  if (!isMultipart) {
    headers["Content-Type"] = "application/json"
  }
  const res = await fetch(`${window.location.origin}/api/${endpoint}`, {
    method: "POST",
    headers,
    body,
  })
  if (res.status === 401) {
    notifyWebUnauthorized(
      unauthorizedSource(res.headers.get("www-authenticate"))
    )
    throw new Error("Unauthorized")
  }
  if (!res.ok) {
    const err = await res.json().catch(() => ({
      code: "network_error",
      message: `HTTP ${res.status}`,
    }))
    throw err
  }
  return res
}

export interface UploadWorkspaceFileArgs {
  rootPath: string
  targetPath: string
  file: File
  relativePath?: string | null
  signal?: AbortSignal
  /**
   * Byte-level progress callback fired on the request body as the
   * browser uploads it. `total` may equal 0 on streams where the size
   * is not pre-computable (rare for `File` objects but possible for
   * `Blob` slices) — callers should treat 0 as "unknown" rather than
   * "complete".
   */
  onProgress?: (loaded: number, total: number) => void
}

/**
 * Upload one workspace file. Two transports:
 *
 *   - **Web** — `XMLHttpRequest` direct to `/api/upload_workspace_file`,
 *     so we get byte-level upload progress and `AbortSignal` honoring.
 *   - **Remote desktop** — uses `uploadWorkspaceLocalPathsToRemote` with
 *     native file paths. Browser `File` objects are intentionally rejected
 *     there because Tauri IPC is not a streaming binary transport.
 *
 * Empty files are allowed: a workspace legitimately contains zero-byte
 * placeholders (`.gitkeep`, `__init__.py`). The chat-attachment uploader
 * still rejects them because feeding nothing to an LLM is meaningless,
 * but here we forward whatever the user picked.
 */
export async function uploadWorkspaceFile(
  args: UploadWorkspaceFileArgs
): Promise<UploadWorkspaceFileResult> {
  assertWorkspaceFileApiAvailable("uploadWorkspaceFile")

  if (isRemoteDesktopMode()) {
    throw new Error(
      "uploadWorkspaceFile requires browser File input; use uploadWorkspaceLocalPathsToRemote in remote desktop mode"
    )
  }

  if (isRelayEmbedded()) {
    // Inside the relay Shell: the Shell streams the file through its tunnel,
    // text fields first as the backend needs them.
    const fields: [string, string][] = [
      ["root_path", args.rootPath],
      ["target_path", args.targetPath],
    ]
    if (args.relativePath) fields.push(["relative_path", args.relativePath])
    return relayUploadJson<UploadWorkspaceFileResult>({
      path: "/api/upload_workspace_file",
      fields,
      files: [{ field: "file", file: args.file }],
      onProgress: args.onProgress,
      signal: args.signal,
    })
  }

  return new Promise<UploadWorkspaceFileResult>((resolve, reject) => {
    const token = getCodegToken()
    const xhr = new XMLHttpRequest()
    xhr.open("POST", `${window.location.origin}/api/upload_workspace_file`)
    for (const [name, value] of Object.entries(codegAuthHeaders(token))) {
      xhr.setRequestHeader(name, value)
    }

    if (args.onProgress) {
      const onProgress = args.onProgress
      xhr.upload.onprogress = (event) => {
        if (event.lengthComputable) {
          onProgress(event.loaded, event.total)
        }
      }
    }

    xhr.onload = () => {
      if (xhr.status === 401) {
        notifyWebUnauthorized(
          unauthorizedSource(xhr.getResponseHeader("www-authenticate"))
        )
        reject(new Error("Unauthorized"))
        return
      }
      if (xhr.status < 200 || xhr.status >= 300) {
        let err: unknown
        try {
          err = JSON.parse(xhr.responseText) as unknown
        } catch {
          err = {
            code: "network_error",
            message: `HTTP ${xhr.status}`,
          }
        }
        reject(err)
        return
      }
      try {
        resolve(JSON.parse(xhr.responseText) as UploadWorkspaceFileResult)
      } catch (e) {
        reject(e instanceof Error ? e : new Error(String(e)))
      }
    }
    xhr.onerror = () => reject(new Error("Network error during upload"))
    xhr.onabort = () => reject(new DOMException("Upload aborted", "AbortError"))

    // Wire the AbortSignal. The listener is removed on `loadend` so a
    // long-lived controller shared across many sequential uploads
    // doesn't leak listeners (the parent XHR will have been GC'd
    // anyway, but the listener kept a strong reference until then).
    if (args.signal) {
      if (args.signal.aborted) {
        xhr.abort()
        return
      }
      const signal = args.signal
      const onAbort = () => xhr.abort()
      signal.addEventListener("abort", onAbort, { once: true })
      xhr.addEventListener("loadend", () => {
        signal.removeEventListener("abort", onAbort)
      })
    }

    // Order matters: the backend reads text fields before the `file`
    // stream so it can resolve the destination before any bytes land.
    const form = new FormData()
    form.append("root_path", args.rootPath)
    form.append("target_path", args.targetPath)
    if (args.relativePath) {
      form.append("relative_path", args.relativePath)
    }
    form.append("file", args.file, args.file.name)
    xhr.send(form)
  })
}

export interface RemoteWorkspaceUploadPathEntry {
  localPath: string
  relativePath?: string | null
}

export interface RemoteWorkspaceUploadPathsResult {
  transferId: string
  files: UploadWorkspaceFileResult[]
  bytes: number
}

export async function uploadWorkspaceLocalPathsToRemote(args: {
  rootPath: string
  targetPath: string
  entries: RemoteWorkspaceUploadPathEntry[]
}): Promise<RemoteWorkspaceUploadPathsResult> {
  const connectionId = getActiveRemoteConnectionId()
  if (connectionId === null) {
    throw new Error(
      "uploadWorkspaceLocalPathsToRemote: no active remote connection"
    )
  }
  try {
    return await getShellTransport().call<RemoteWorkspaceUploadPathsResult>(
      "remote_upload_workspace_paths",
      {
        connectionId,
        rootPath: args.rootPath,
        targetPath: args.targetPath,
        entries: args.entries,
      }
    )
  } catch (err) {
    if (isRemoteAuthenticationFailed(err)) {
      notifyRemoteDesktopUnauthorized()
    }
    throw err
  }
}

export interface WorkspaceTransferProgress {
  transferId: string
  direction: "upload" | "download"
  loaded: number
  total: number | null
  state: "running" | "done" | "cancelled" | "error"
  path?: string | null
  error?: string | null
}

export async function listenWorkspaceTransferProgress(
  handler: (event: WorkspaceTransferProgress) => void
): Promise<() => void> {
  if (!isDesktop()) return () => {}
  const { listen } = await import("@tauri-apps/api/event")
  return listen<WorkspaceTransferProgress>(
    "workspace://transfer-progress",
    (event) => handler(event.payload)
  )
}

export async function cancelWorkspaceTransfer(
  transferId: string
): Promise<boolean> {
  return getShellTransport().call<boolean>("remote_cancel_workspace_transfer", {
    transferId,
  })
}

function isRemoteAuthenticationFailed(err: unknown): boolean {
  return (
    typeof err === "object" &&
    err !== null &&
    "code" in err &&
    (err as { code?: unknown }).code === "authentication_failed"
  )
}

export function isUploadAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === "AbortError"
}

interface WorkspaceDownloadTicket {
  ticket: string
  url: string
  filename: string
  expiresAt: number
}

type WorkspaceDownloadKind = "file" | "dir"

function openBrowserDownloadUrl(url: string, filename: string): void {
  const anchor = document.createElement("a")
  anchor.href = url
  anchor.download = filename
  anchor.rel = "noopener"
  document.body.appendChild(anchor)
  anchor.click()
  anchor.remove()
}

async function createWorkspaceDownloadTicket(args: {
  rootPath: string
  path: string
  kind: WorkspaceDownloadKind
}): Promise<WorkspaceDownloadTicket> {
  const res = await workspaceFileFetch(
    "workspace_download_ticket",
    JSON.stringify(args),
    false
  )
  return res.json()
}

/**
 * Sentinel return from a remote-desktop download path when the user
 * cancels the Tauri save dialog. Web mode never returns this — the
 * browser owns the download manager and there's no per-call cancel.
 */
export const WORKSPACE_DOWNLOAD_CANCELLED = "cancelled" as const

export type WorkspaceDownloadResult =
  | { status: "started" }
  | { status: "done"; savedPath?: string; bytes?: number; transferId?: string }
  | { status: typeof WORKSPACE_DOWNLOAD_CANCELLED }

export async function downloadWorkspaceFile(
  rootPath: string,
  path: string,
  fileName: string
): Promise<WorkspaceDownloadResult> {
  assertWorkspaceFileApiAvailable("downloadWorkspaceFile")

  if (isRemoteDesktopMode()) {
    return downloadWorkspaceViaRemoteProxy({
      endpoint: "remote_download_workspace_file",
      rootPath,
      path,
      suggestedName: fileName,
    })
  }

  const ticket = await createWorkspaceDownloadTicket({
    rootPath,
    path,
    kind: "file",
  })
  openBrowserDownloadUrl(ticket.url, ticket.filename || fileName)
  return { status: "started" }
}

export async function downloadWorkspaceDir(
  rootPath: string,
  path: string,
  dirName: string
): Promise<WorkspaceDownloadResult> {
  assertWorkspaceFileApiAvailable("downloadWorkspaceDir")

  if (isRemoteDesktopMode()) {
    return downloadWorkspaceViaRemoteProxy({
      endpoint: "remote_download_workspace_dir",
      rootPath,
      path,
      suggestedName: `${dirName}.zip`,
    })
  }

  const ticket = await createWorkspaceDownloadTicket({
    rootPath,
    path,
    kind: "dir",
  })
  openBrowserDownloadUrl(ticket.url, ticket.filename || `${dirName}.zip`)
  return { status: "started" }
}

async function downloadWorkspaceViaRemoteProxy(opts: {
  endpoint: "remote_download_workspace_file" | "remote_download_workspace_dir"
  rootPath: string
  path: string
  suggestedName: string
}): Promise<WorkspaceDownloadResult> {
  const connectionId = getActiveRemoteConnectionId()
  if (connectionId === null) {
    throw new Error(
      "downloadWorkspaceFile (remote): no active remote connection"
    )
  }
  const { save } = await import("@tauri-apps/plugin-dialog")
  const savePath = await save({ defaultPath: opts.suggestedName })
  if (!savePath) {
    return { status: WORKSPACE_DOWNLOAD_CANCELLED }
  }
  const { invoke } = await import("@tauri-apps/api/core")
  let result: { transferId: string; bytes: number }
  try {
    result = await invoke<{ transferId: string; bytes: number }>(
      opts.endpoint,
      {
        connectionId,
        rootPath: opts.rootPath,
        path: opts.path,
        savePath,
      }
    )
  } catch (err) {
    if (isRemoteAuthenticationFailed(err)) {
      notifyRemoteDesktopUnauthorized()
    }
    throw err
  }
  return {
    status: "done",
    savedPath: savePath,
    bytes: result.bytes,
    transferId: result.transferId,
  }
}

// File tree and git log commands

export async function getFileTree(
  path: string,
  maxDepth?: number
): Promise<FileTreeNode[]> {
  return getTransport().call("get_file_tree", {
    path,
    maxDepth: maxDepth ?? null,
  })
}

/**
 * Enumerate every non-ignored file/dir under `path`, without a depth cap.
 * This can return millions of entries; search surfaces use searchWorkspaceFiles
 * to keep the renderer's payload and retained state bounded.
 */
export async function listWorkspaceFiles(
  path: string
): Promise<WorkspaceFileEntry[]> {
  return getTransport().call("list_workspace_files", { path })
}

/** Compatibility no-op. Discovery starts only with a cancellable query. */
export async function prepareWorkspaceFileSearch(path: string): Promise<void> {
  return getTransport().call("prepare_workspace_file_search", { path })
}

/** Rank across the workspace and transfer only a bounded set of matches. */
export async function searchWorkspaceFiles(
  path: string,
  query: string,
  options: {
    limit?: number
    filesOnly?: boolean
    refresh?: boolean
    /** Reject a cached snapshot built more than this many ms ago. */
    maxAgeMs?: number
    request?: { consumerId: string; generation: number }
    signal?: AbortSignal
  } = {}
): Promise<WorkspaceFileEntry[]> {
  const {
    signal,
    request = { consumerId: randomUUID(), generation: 0 },
    ...params
  } = options
  if (signal?.aborted) return []
  const transport = getTransport()
  const cancel = () => {
    void transport
      .call("cancel_workspace_file_search", { request })
      .catch(() => {})
  }
  signal?.addEventListener("abort", cancel, { once: true })
  try {
    return await transport.call(
      "search_workspace_files",
      {
        path,
        query,
        ...params,
        request,
      },
      {
        // The backend bounds queue wait + traversal to five minutes. Give both
        // HTTP transports time to receive that result, including a cold build.
        timeoutMs: 330_000,
      }
    )
  } finally {
    signal?.removeEventListener("abort", cancel)
  }
}

export async function startWorkspaceStateStream(
  rootPath: string,
  wantsTreeGit = true
): Promise<WorkspaceSnapshotResponse> {
  return getTransport().call("start_workspace_state_stream", {
    rootPath,
    wantsTreeGit,
  })
}

export async function stopWorkspaceStateStream(
  rootPath: string,
  wantsTreeGit = true
): Promise<void> {
  return getTransport().call("stop_workspace_state_stream", {
    rootPath,
    wantsTreeGit,
  })
}

export async function getWorkspaceSnapshot(
  rootPath: string,
  sinceSeq?: number
): Promise<WorkspaceSnapshotResponse> {
  return getTransport().call("get_workspace_snapshot", {
    rootPath,
    sinceSeq: sinceSeq ?? null,
  })
}

export async function readFileBase64(
  path: string,
  maxBytes?: number
): Promise<string> {
  return getTransport().call("read_file_base64", {
    path,
    maxBytes: maxBytes ?? null,
  })
}

// Workspace-confined base64 read: `path` is relative to `rootPath` and is
// canonicalized server-side (resolving symlinks), so it can never read outside
// the workspace. Used by the HTML preview to inline local sub-resources safely.
export async function readWorkspaceFileBase64(
  rootPath: string,
  path: string,
  maxBytes?: number
): Promise<string> {
  return getTransport().call("read_workspace_file_base64", {
    rootPath,
    path,
    maxBytes: maxBytes ?? null,
  })
}

export async function readFilePreview(
  rootPath: string,
  path: string
): Promise<FilePreviewContent> {
  return getTransport().call("read_file_preview", { rootPath, path })
}

export async function readFileForEdit(
  rootPath: string,
  path: string
): Promise<FileEditContent> {
  return getTransport().call("read_file_for_edit", { rootPath, path })
}

export async function saveFileContent(
  rootPath: string,
  path: string,
  content: string,
  expectedEtag?: string | null
): Promise<FileSaveResult> {
  return getTransport().call("save_file_content", {
    rootPath,
    path,
    content,
    expectedEtag: expectedEtag ?? null,
  })
}

export async function saveFileCopy(
  rootPath: string,
  path: string,
  content: string
): Promise<FileSaveResult> {
  return getTransport().call("save_file_copy", {
    rootPath,
    path,
    content,
  })
}

export async function renameFileTreeEntry(
  rootPath: string,
  path: string,
  newName: string
): Promise<string> {
  return getTransport().call("rename_file_tree_entry", {
    rootPath,
    path,
    newName,
  })
}

/**
 * Move a file/directory into a different directory of the same workspace,
 * keeping its name. `sourcePath` and `destDir` are workspace-relative
 * (forward slashes); `destDir` is `""` for the workspace root. Resolves to the
 * moved entry's new workspace-relative path.
 */
export async function moveFileTreeEntry(
  rootPath: string,
  sourcePath: string,
  destDir: string
): Promise<string> {
  return getTransport().call("move_file_tree_entry", {
    rootPath,
    sourcePath,
    destDir,
  })
}

export async function deleteFileTreeEntry(
  rootPath: string,
  path: string
): Promise<void> {
  return getTransport().call("delete_file_tree_entry", { rootPath, path })
}

export async function createFileTreeEntry(
  rootPath: string,
  path: string,
  name: string,
  kind: "file" | "dir"
): Promise<string> {
  return getTransport().call("create_file_tree_entry", {
    rootPath,
    path,
    name,
    kind,
  })
}

export async function gitLog(
  path: string,
  limit?: number,
  branch?: string,
  remote?: string,
  skip?: number,
  author?: string,
  allBranches?: boolean,
  withFiles?: boolean
): Promise<GitLogResult> {
  return getTransport().call("git_log", {
    path,
    limit: limit ?? null,
    branch: branch ?? null,
    remote: remote ?? null,
    skip: skip ?? null,
    author: author ?? null,
    allBranches: allBranches ?? null,
    withFiles: withFiles ?? null,
  })
}

export async function gitCurrentUser(path: string): Promise<string | null> {
  return getTransport().call("git_current_user", { path })
}

export async function gitCommitFiles(
  path: string,
  commit: string
): Promise<GitLogFileChange[]> {
  return getTransport().call("git_commit_files", { path, commit })
}

// On-demand author search for the log filter — real repo authors matching
// `query` (case-insensitive, most-active first). Debounced client-side; no
// upfront full-repo scan.
export async function gitSearchAuthors(
  path: string,
  query: string,
  limit?: number
): Promise<string[]> {
  return getTransport().call("git_search_authors", {
    path,
    query,
    limit: limit ?? null,
  })
}

export async function gitCommitBranches(
  path: string,
  commit: string
): Promise<string[]> {
  return getTransport().call("git_commit_branches", { path, commit })
}

export async function gitReset(
  path: string,
  commit: string,
  mode: GitResetMode
): Promise<void> {
  return getTransport().call("git_reset", { path, commit, mode })
}

// Terminal commands

export async function terminalSpawn(
  workingDir: string,
  shell?: string,
  initialCommand?: string,
  terminalId?: string
): Promise<string> {
  return getTransport().call("terminal_spawn", {
    workingDir,
    shell: shell ?? null,
    initialCommand: initialCommand ?? null,
    terminalId: terminalId ?? null,
  })
}

export async function terminalWrite(
  terminalId: string,
  data: string
): Promise<void> {
  return getTransport().call("terminal_write", { terminalId, data })
}

export async function terminalResize(
  terminalId: string,
  cols: number,
  rows: number
): Promise<void> {
  return getTransport().call("terminal_resize", { terminalId, cols, rows })
}

/**
 * Recent output of an already-running terminal, for a viewer attaching to a
 * PTY it did not spawn (a canvas terminal card or restored panel tab).
 * `alive: false, exists: true` carries retained final output; `exists: false`
 * means no session is known. Older backends omit `exists`.
 *
 * Subscribe to `terminal://output/<id>` BEFORE calling this, and drop the
 * events whose `seq` is at or below the returned `seq` — that overlap is
 * already in `data`. See `TerminalEvent.seq`.
 */
export async function terminalSnapshot(
  terminalId: string
): Promise<TerminalSnapshot> {
  return getTransport().call("terminal_snapshot", { terminalId })
}

/** Close a terminal: ends its process and forgets it, output included. */
export async function terminalKill(terminalId: string): Promise<void> {
  return getTransport().call("terminal_kill", { terminalId })
}

/**
 * End a terminal's process but keep the terminal: its final output stays on
 * the backend for the tab still showing it, as after a natural exit, until
 * `terminalKill` closes it. A server without `keepOutput` closes it instead.
 */
export async function terminalStop(terminalId: string): Promise<void> {
  return getTransport().call("terminal_kill", { terminalId, keepOutput: true })
}

export async function terminalList(): Promise<TerminalInfo[]> {
  return getTransport().call("terminal_list")
}

// ── Web Server Management ──

export interface WebServerInfo {
  port: number
  token: string
  addresses: string[]
  /** Address the listener is bound to: `0.0.0.0` (every interface, so the
   *  local network can reach it) or `127.0.0.1` (this machine only). */
  bindHost: string
}

/** Bind hosts the desktop web service can be configured with (Rust
 *  `WEB_SERVICE_HOST_CANDIDATES`); the first is the default. */
export const WEB_SERVICE_HOSTS = ["0.0.0.0", "127.0.0.1"] as const
export type WebServiceHost = (typeof WEB_SERVICE_HOSTS)[number]
export const DEFAULT_WEB_SERVICE_HOST: WebServiceHost = "0.0.0.0"

/** Broadcast whenever the desktop web service starts or stops, from any
 *  window or from auto-start. Carries only `running`; re-read the status. */
export const WEB_SERVICE_STATUS_CHANGED_EVENT = "web-service://status-changed"

export async function startWebServer(params?: {
  port?: number
  host?: string
  token?: string | null
}): Promise<WebServerInfo> {
  return getTransport().call("start_web_server", {
    port: params?.port ?? null,
    host: params?.host ?? null,
    token: params?.token ?? null,
  })
}

export async function stopWebServer(): Promise<void> {
  return getTransport().call("stop_web_server")
}

export async function getWebServerStatus(): Promise<WebServerInfo | null> {
  return getTransport().call("get_web_server_status")
}

/** Direct access's saved settings. */
export interface WebServiceConfig {
  token: string | null
  port: number | null
  /** Read only: direct access was left on, so it reopens when Codeg
   *  starts. The backend records it on every start and stop and ignores it
   *  on update (see {@link WebServiceConfigUpdate}). */
  readonly autoStart: boolean
  /** Saved bind host; `null`/absent means never chosen (the default). */
  host?: WebServiceHost | null
}

export async function getWebServiceConfig(): Promise<WebServiceConfig> {
  return getTransport().call("get_web_service_config")
}

/** Whether `codeg-cli` on this machine can reach this runtime. */
export async function getCliAccessStatus(): Promise<CliAccessStatus> {
  return getTransport().call("cli_access_status")
}

/** Turn command-line access on or off; applied at once. */
export async function setCliAccessEnabled(
  enabled: boolean,
  options?: CallOptions
): Promise<CliAccessStatus> {
  return getTransport().call("cli_access_set_enabled", { enabled }, options)
}

/** Desktop only: whether this app's `codeg-cli` is on the user's PATH. Asked
 *  of this window's own app, even one bound to a remote server. */
export async function getCliToolStatus(): Promise<CliToolStatus> {
  return getShellTransport().call("cli_tool_status")
}

/** Desktop only: put this app's `codeg-cli` on the user's PATH. On macOS
 *  this may ask for an administrator's password. */
export async function installCliTool(): Promise<CliToolStatus> {
  return getShellTransport().call("cli_tool_install")
}

/** What an update sends: the settings without whether it is on. */
export type WebServiceConfigUpdate = Omit<WebServiceConfig, "autoStart">

export async function updateWebServiceConfig(
  config: WebServiceConfigUpdate
): Promise<WebServiceConfig> {
  return getTransport().call("update_web_service_config", { config })
}

export type WebServicePortState = "free" | "occupied" | "unknown"

export interface WebServicePortProbe {
  port: number
  state: WebServicePortState
}

export async function probeWebServicePort(
  port?: number
): Promise<WebServicePortProbe> {
  return getTransport().call("probe_web_service_port", {
    port: port ?? null,
  })
}

// ─── Chat Channels ───

export async function listChatChannels(): Promise<ChatChannelInfo[]> {
  return getTransport().call("list_chat_channels")
}

export async function createChatChannel(params: {
  name: string
  channelType: string
  configJson: string
  enabled: boolean
  dailyReportEnabled: boolean
  dailyReportTime?: string | null
}): Promise<ChatChannelInfo> {
  return getTransport().call("create_chat_channel", {
    name: params.name,
    channelType: params.channelType,
    configJson: params.configJson,
    enabled: params.enabled,
    dailyReportEnabled: params.dailyReportEnabled,
    dailyReportTime: params.dailyReportTime ?? null,
  })
}

export async function updateChatChannel(params: {
  id: number
  name?: string | null
  enabled?: boolean | null
  configJson?: string | null
  eventFilterJson?: string | null
  dailyReportEnabled?: boolean | null
  dailyReportTime?: string | null
}): Promise<ChatChannelInfo> {
  return getTransport().call("update_chat_channel", {
    id: params.id,
    name: params.name ?? null,
    enabled: params.enabled ?? null,
    configJson: params.configJson ?? null,
    eventFilterJson: params.eventFilterJson ?? null,
    dailyReportEnabled: params.dailyReportEnabled ?? null,
    dailyReportTime: params.dailyReportTime ?? null,
  })
}

export async function deleteChatChannel(id: number): Promise<void> {
  return getTransport().call("delete_chat_channel", { id })
}

export async function saveChatChannelToken(
  channelId: number,
  token: string
): Promise<void> {
  return getTransport().call("save_chat_channel_token", { channelId, token })
}

export async function getChatChannelHasToken(
  channelId: number
): Promise<boolean> {
  return getTransport().call("get_chat_channel_has_token", { channelId })
}

export async function deleteChatChannelToken(channelId: number): Promise<void> {
  return getTransport().call("delete_chat_channel_token", { channelId })
}

export async function connectChatChannel(id: number): Promise<void> {
  return getTransport().call("connect_chat_channel", { id })
}

export async function disconnectChatChannel(id: number): Promise<void> {
  return getTransport().call("disconnect_chat_channel", { id })
}

export async function testChatChannel(id: number): Promise<void> {
  return getTransport().call("test_chat_channel", { id })
}

export async function getChatChannelStatus(): Promise<ChannelStatusInfo[]> {
  return getTransport().call("get_chat_channel_status")
}

export async function listChatChannelMessages(params: {
  channelId: number
  limit?: number
  offset?: number
}): Promise<ChatChannelMessageLog[]> {
  return getTransport().call("list_chat_channel_messages", {
    channelId: params.channelId,
    limit: params.limit ?? null,
    offset: params.offset ?? null,
  })
}

export async function getChatCommandPrefix(): Promise<string> {
  return getTransport().call("get_chat_command_prefix")
}

export async function setChatCommandPrefix(prefix: string): Promise<void> {
  return getTransport().call("set_chat_command_prefix", { prefix })
}

export async function getChatEventFilter(): Promise<string[] | null> {
  return getTransport().call("get_chat_event_filter")
}

export async function setChatEventFilter(
  filter: string[] | null
): Promise<void> {
  return getTransport().call("set_chat_event_filter", { filter })
}

export async function getChatEventWebhooks(): Promise<WebhookConfig[]> {
  return getTransport().call("get_chat_event_webhooks")
}

export async function setChatEventWebhooks(
  webhooks: WebhookConfig[]
): Promise<void> {
  return getTransport().call("set_chat_event_webhooks", { webhooks })
}

export async function getChatEventTopLevelOnly(): Promise<boolean> {
  return getTransport().call("get_chat_event_top_level_only")
}

export async function setChatEventTopLevelOnly(
  enabled: boolean
): Promise<void> {
  return getTransport().call("set_chat_event_top_level_only", { enabled })
}

export async function getChatMessageLanguage(): Promise<string> {
  return getTransport().call("get_chat_message_language")
}

export async function setChatMessageLanguage(language: string): Promise<void> {
  return getTransport().call("set_chat_message_language", { language })
}

// ─── WeChat QR Code Auth ───

export async function weixinGetQrcode(): Promise<{
  qrcode_id: string
  qrcode_img_content: string
}> {
  return getTransport().call("weixin_get_qrcode")
}

export async function weixinCheckQrcode(
  channelId: number,
  qrcode: string
): Promise<{
  status: string
}> {
  return getTransport().call("weixin_check_qrcode", { channelId, qrcode })
}

// ---------------------------------------------------------------------------
// Model Providers
// ---------------------------------------------------------------------------

/** Keep the /model picker ids codeg adds for an unbound Claude agent; returns
 *  how many running sessions now need a restart. */
export async function acpUpdateClaudeModelPicker(
  models: string[]
): Promise<number> {
  return getTransport().call("acp_update_claude_model_picker", { models })
}

/** The models a provider lists, asked the way the agent itself would ask.
 *  Fails with a `providerModels.<code>` i18n key. */
export async function listProviderModels(
  params: ProviderModelsRequest
): Promise<ProviderModelList> {
  return getTransport().call("list_provider_models", { params })
}

// ─── SpaceRing account (this Codeg's own) ───────────────────────────────
// The account of the Codeg this window talks to — the desktop app's, or a
// codeg-server's — which SpaceRing's hosted relay uses. Not Codeg Web's
// per-browser sign-in (`lib/srn-account/web-source.ts`). The same commands
// answer as Tauri commands and as `POST /api/<name>`; a relay refuses them.

/** The account as it is (`loading` until the token store has been read). */
export async function getSrnInstanceAccount(): Promise<SrnAccountState> {
  return getTransport().call("srn_account")
}

/** Checks the account with SpaceRing; `user` is the person's "check
 *  again", which is not throttled. */
export async function checkSrnInstanceOnline(
  trigger: SrnCheckTrigger = "user"
): Promise<SrnAccountState> {
  return getTransport().call("srn_check_online", { trigger })
}

/** Who is signed in, and where this page may manage the account
 *  (`manage`) — the one account route a relay lets through. No
 *  authorization page, no scopes, no problem: the phone UI's account card
 *  reads it. */
export async function srnAccountSummary(): Promise<SrnAccountSummary> {
  return getTransport().call("srn_account_summary")
}

/** Ends the sign-in waiting for the browser, if any. `options`: a typed
 *  access token confirming it (a device token is refused). */
export async function cancelSrnInstanceSignIn(
  options?: CallOptions
): Promise<SrnAccountState> {
  return getTransport().call("srn_cancel_sign_in", undefined, options)
}

/** Signs out. `expectedSrn`: the account shown — nothing happens if another
 *  one is signed in by then. `options`: a typed access token confirming it
 *  (a device token is refused). */
export async function signOutSrnInstance(
  expectedSrn?: number,
  options?: CallOptions
): Promise<SrnSignOutResult> {
  return getTransport().call(
    "srn_sign_out",
    {
      expectedSrn,
      locale: getCurrentEffectiveAppLocale(),
    },
    options
  )
}

/** Desktop: starts a sign-in in the system browser (loopback return). */
export async function signInSrnInstanceOnDesktop(): Promise<SrnAccountState> {
  return getTransport().call("srn_sign_in", {
    locale: getCurrentEffectiveAppLocale(),
  })
}

/** Desktop: opens the waiting sign-in's page in the system browser again. */
export async function reopenSrnInstanceSignIn(): Promise<SrnAccountState> {
  return getTransport().call("srn_reopen_sign_in")
}

export interface SrnInstanceLogin {
  /** SpaceRing's authorization page, for this page to open. */
  authorizeUrl: string
}

/** codeg-server: starts a sign-in that returns to `<origin>/srn-callback/`.
 *  `origin` is this page's `window.location.origin`. */
export async function beginSrnInstanceLogin(
  origin: string,
  options?: CallOptions
): Promise<SrnInstanceLogin> {
  return getTransport().call(
    "srn_instance_begin_login",
    { origin, locale: getCurrentEffectiveAppLocale() },
    options
  )
}

/** codeg-server: hands over the code and state SpaceRing sent the browser
 *  back with (`/srn-callback/`'s fragment). */
export async function completeSrnInstanceLogin(
  code: string,
  state: string,
  options?: CallOptions
): Promise<SrnAccountState> {
  return getTransport().call("srn_instance_complete", { code, state }, options)
}

// ─── Delegation settings ───────────────────────────────────────────────

export interface DelegationSettings {
  enabled: boolean
  depth_limit: number
  /** How many agents of one conversation may run at once (1–64). */
  parallel_limit: number
  /** Optional per-agent overrides applied when an agent starts another one.
   * Keyed by `agent_type`. Missing entries mean "use agent defaults."
   * Leaving an entry out of a save removes it. */
  agent_defaults?: Partial<Record<AgentType, DelegationAgentDefaults>>
}

export async function getDelegationSettings(): Promise<DelegationSettings> {
  return getTransport().call("get_delegation_settings")
}

export async function setDelegationSettings(
  settings: DelegationSettings
): Promise<DelegationSettings> {
  return getTransport().call("set_delegation_settings", { settings })
}

// ─── codeg-mcp service status ──────────────────────────────────────────

/** Headline verdict from Rust `CodegMcpServiceState`. Ordered by which problem
 * to solve first: only `stopped` is repairable from this process. */
export type CodegMcpServiceState =
  | "stopped"
  | "unavailable"
  | "disabled"
  | "running"

/** One toggleable companion tool group, named by its `--features` slug. */
export interface CodegMcpToolGroup {
  key: string
  enabled: boolean
  /** The group this one lives inside, when it lives inside one
   * (`browser_eval` inside `browser`). Sent by the backend so the two
   * surfaces that render this list cannot disagree about which switch gates
   * which. Absent for a group proper. */
  requires?: string | null
}

/** Mirror of Rust `CodegMcpServiceStatus`. */
export interface CodegMcpServiceStatus {
  state: CodegMcpServiceState
  /** Whether the broker socket answered a liveness ping just now. */
  listening: boolean
  socket_path: string
  /** Resolved `codeg-mcp` path; `null` when the lookup came up empty. */
  binary_path: string | null
  tool_groups: CodegMcpToolGroup[]
  companion_count: number
  session_count: number
  active_delegations: number
  depth_limit: number
  /** Unix millis of the bind that produced the current accept loop. */
  started_at: number | null
  last_error: string | null
  /** False in runtimes that never bound a socket — hide the start button
   * rather than offer one that can only fail. */
  can_start: boolean
}

export async function getCodegMcpServiceStatus(): Promise<CodegMcpServiceStatus> {
  return getTransport().call("get_codeg_mcp_service_status")
}

/** Bind the broker socket if it isn't already answering. Idempotent. */
export async function startCodegMcpService(): Promise<void> {
  return getTransport().call("start_codeg_mcp_service")
}

/** Flip one tool group by the slug the status report uses. The backend
 * dispatches to that feature's own settings writer, so this is the same write
 * the settings window performs — sibling fields and change events included. */
export async function setCodegMcpToolGroup(
  key: string,
  enabled: boolean
): Promise<void> {
  return getTransport().call("set_codeg_mcp_tool_group", { key, enabled })
}

// ─── Generative UI (the ui-render skill) ────────────────────────────────
// Enabled per agent like the bundled packs; link statuses reuse the Expert*
// DTOs, with `expertId` carrying the skill's id.

/** Mirror of Rust `GenerativeUiSkillInfo`. */
export interface GenerativeUiSkillInfo {
  /** The skill's name: its folder, and what the user types (`/ui-render`). */
  id: string
  /** The central skill store holds a skill of that name the user made, so
   *  Codeg leaves the skill alone until it is renamed. */
  conflict: boolean
}

export async function generativeUiSkillInfo(): Promise<GenerativeUiSkillInfo> {
  return getTransport().call("generative_ui_skill_info")
}

/** One round-trip snapshot of the skill's link state for every agent. */
export async function generativeUiListAllInstallStatuses(): Promise<
  ExpertInstallStatus[]
> {
  return getTransport().call("generative_ui_list_all_install_statuses")
}

/** Apply a batch of enable/disable ops; returns one result per op. */
export async function generativeUiApplyLinks(
  ops: LinkOp[]
): Promise<LinkOpResult[]> {
  return getTransport().call("generative_ui_apply_links", { ops })
}

/** A UI pack skill's `SKILL.md`, for the matrix's preview drawer: of
 *  `skillId` (`ui-render` or `codeg-extension-authoring`), `ui-render`'s
 *  when left out. */
export async function generativeUiReadContent(
  skillId?: string
): Promise<string> {
  return getTransport().call(
    "generative_ui_read_content",
    skillId === undefined ? undefined : { skillId }
  )
}

// ─── Live feedback settings + submit ───────────────────────────────────

/** Mirror of Rust `FeedbackSettings`. */
export interface FeedbackSettings {
  enabled: boolean
}

export async function getFeedbackSettings(): Promise<FeedbackSettings> {
  return getTransport().call("get_feedback_settings")
}

export async function setFeedbackSettings(
  settings: FeedbackSettings
): Promise<FeedbackSettings> {
  return getTransport().call("set_feedback_settings", { settings })
}

/**
 * Submit a live-feedback note to a running connection (the `check_user_feedback`
 * steering path). Returns the stored note (it also arrives via the
 * `feedback_submitted` event). Rejects when no turn is in flight — callers
 * detect that with `isNoActiveTurnRejection` and fall back to a normal prompt.
 *
 * `blocks` (optional) is the full prompt-block draft when the note carries
 * image attachments; `text` stays the recorded/display form. Blocks ride the
 * native `_session/steering` wire only — the backend rejects them on the pull
 * path (same `NoActiveTurn` fallback) so an attachment is never silently
 * dropped. Uploaded payloads are stripped to their `file://` markers in every
 * HTTP-body mode, exactly like `acpPrompt`; the backend re-hydrates them.
 *
 * `requestId` (optional, a fresh one per press) names this note. Submitted
 * again under it, it goes in once, and the answer is what became of it then,
 * also after its turn's end: so an answer that got lost is asked for again.
 * `turn` is aborted when another turn starts: a note that never arrived would
 * go into that one, so from then on its answer stays lost.
 */
export async function submitSessionFeedback(
  connectionId: string,
  text: string,
  blocks?: PromptInputBlock[] | null,
  requestId?: string,
  turn?: AbortSignal
): Promise<FeedbackItem> {
  return feedbackItemOrThrow(
    await submitSessionFeedbackOutcome(
      connectionId,
      text,
      blocks,
      requestId,
      turn
    )
  )
}

/**
 * Submit a note and read what happened to it (`FeedbackSubmitOutcome`):
 * `submitted` (the stored note), `rerouted` (not consumed — every case that
 * used to be `NoActiveTurn`; `handle` is null unless an extension admitted
 * it) or `denied`. Same arguments and stripping as `submitSessionFeedback`.
 */
export async function submitSessionFeedbackOutcome(
  connectionId: string,
  text: string,
  blocks?: PromptInputBlock[] | null,
  requestId?: string,
  turn?: AbortSignal
): Promise<FeedbackSubmitOutcome> {
  const args = {
    connectionId,
    text,
    blocks:
      blocks && blocks.length > 0
        ? stripUploadedImagePayloads(
            blocks,
            !isDesktop() || getActiveRemoteConnectionId() !== null
          )
        : null,
    ...(requestId ? { requestId } : {}),
  }
  const submit = (options?: CallOptions) =>
    getTransport().call<unknown>("submit_session_feedback", args, options)
  return readFeedbackOutcome(
    await submit().catch((error: unknown) => {
      if (!requestId || hasOwnBackend() || !isAnswerLost(error)) throw error
      return askWhatBecameOfIt(submit, error, turn)
    })
  )
}

/** Submits a note again whose answer got `lost`, until there is one or its
 *  turn isn't the running one any more. */
async function askWhatBecameOfIt(
  submit: (options: CallOptions) => Promise<unknown>,
  lost: unknown,
  turn: AbortSignal | undefined
): Promise<unknown> {
  const call = { ...untilAnswered(), signal: turn }
  try {
    await acpPromptsSent([], call)
  } catch {
    // An older server doesn't know the note by its id: it would go in twice.
    throw lost
  }
  try {
    return await submit(call)
  } catch (error) {
    // Codeg was started anew, and doesn't know what went in before.
    throw turn?.aborted || isConnectionGoneError(error) ? lost : error
  }
}

/**
 * Trade an unread pull-channel note for a one-time prompt handle, to resend
 * it as a prompt ("resend"). Send the handle with `acpPromptOutcome`'s
 * `promptHandle`. `handle` is null while no extension admitted the note:
 * resend `display.text` as an ordinary prompt then.
 */
export async function exchangeSessionFeedbackHandle(
  connectionId: string,
  feedbackId: string
): Promise<PromptReroute> {
  return getTransport().call<PromptReroute>(
    "exchange_session_feedback_handle",
    { connectionId, feedbackId }
  )
}

/**
 * The original of a prompt an extension rewrote ("view original", plan §7.3
 * "display"), by the conversation row and the prompt's send id. `null` when
 * Codeg holds no original for it — then no rewrite mark is shown.
 */
export async function acpGetPromptOriginal(
  conversationId: number,
  sendId: string
): Promise<PromptOriginal | null> {
  return getTransport().call<PromptOriginal | null>("acp_get_prompt_original", {
    conversationId,
    sendId,
  })
}

// ─── Ask-user-question settings ────────────────────────────────────────────

/** Mirror of Rust `QuestionSettings` (default ON). */
export interface QuestionSettings {
  enabled: boolean
}

export async function getQuestionSettings(): Promise<QuestionSettings> {
  return getTransport().call("get_question_settings")
}

export async function setQuestionSettings(
  settings: QuestionSettings
): Promise<QuestionSettings> {
  return getTransport().call("set_question_settings", { settings })
}

// ─── Get-session-info settings ─────────────────────────────────────────────

/** Mirror of Rust `SessionInfoSettings` (default ON). */
export interface SessionInfoSettings {
  enabled: boolean
}

export async function getSessionInfoSettings(): Promise<SessionInfoSettings> {
  return getTransport().call("get_session_info_settings")
}

export async function setSessionInfoSettings(
  settings: SessionInfoSettings
): Promise<SessionInfoSettings> {
  return getTransport().call("set_session_info_settings", { settings })
}

// ─── Built-in browser tools settings ───────────────────────────────────────

/** Mirror of Rust `BrowserToolsSettings` (default OFF). Whether agents get
 *  `browser_list_tabs` / `browser_snapshot` at all; which individual page they
 *  may read is a separate, per-tab decision made from the tab's own toolbar. */
export interface BrowserToolsSettings {
  enabled: boolean
  /** Whether `browser_eval` exists: an agent running its own code on a shared
   *  page. Off by default and separate from `enabled`, because everything else
   *  in the group is a named act a person sharing a tab can picture and this
   *  is not one of them. Never in force with `enabled` off — the backend drops
   *  it, so a stale `true` cannot outlive the switch above it. Even on, every
   *  individual snippet is shown to the person and approved on its own. */
  eval: boolean
}

export async function getBrowserToolsSettings(): Promise<BrowserToolsSettings> {
  return getTransport().call("get_browser_tools_settings")
}

export async function setBrowserToolsSettings(
  settings: BrowserToolsSettings
): Promise<BrowserToolsSettings> {
  return getTransport().call("set_browser_tools_settings", { settings })
}

// ─── Create-from-chat (chat authoring) settings ────────────────────────────

/** Mirror of Rust `ChatAuthoringSettings`. Both default OFF — these tools write
 * app state (and a scheduled automation goes on to spawn agents), so they are
 * opt-in rather than on like the read-only lookups. */
export interface ChatAuthoringSettings {
  automations_enabled: boolean
  work_tasks_enabled: boolean
}

export async function getChatAuthoringSettings(): Promise<ChatAuthoringSettings> {
  return getTransport().call("get_chat_authoring_settings")
}

export async function setChatAuthoringSettings(
  settings: ChatAuthoringSettings
): Promise<ChatAuthoringSettings> {
  return getTransport().call("set_chat_authoring_settings", { settings })
}

/** Live probe — opens a transient ACP connection to `agent_type`, reads what
 * it advertises (modes / config_options), and tears down. Used by the
 * delegation-settings UI so the option set on screen matches exactly what
 * codeg-mcp will receive when a subagent is spawned for delegation.
 *
 * Does NOT touch what the chat's composer remembers of an agent
 * (`known-agent-options`, `selector-prefs-storage`). */
export async function describeAgentOptions(
  agentType: AgentType,
  workingDir?: string | null,
  /** Config selections to apply on the probe session before reading the
   *  snapshot. Callers pass the model: an agent that derives one option's
   *  choices from another's value (opencode lists `effort` per model) then
   *  answers for the user's selection instead of its own default model. An
   *  applied option still reports the agent's own pick as its `current_value`
   *  (what it runs when left unset), so a "Default" label keeps naming the
   *  agent's model rather than the selection. */
  configValues?: Record<string, string> | null,
  /** The source to probe: sources can offer different models. None: the one
   *  the rules pick. */
  agentInstance?: string | null,
  /** For a session the user starts; else the rules for work nobody watches
   *  pick. */
  newSession = false
): Promise<AgentOptionsSnapshot> {
  // The backend probe has its own 60s timeout (`ConnectionManager::
  // probe_agent_options`) plus 500ms grace + poll/serialization
  // overhead. The default transport timeout of 60s would race with
  // that and surface "Request timed out" before the backend can
  // return `ProbeTimedOut`. 70s gives the backend a clean margin to
  // produce its structured error.
  return getTransport().call(
    "acp_describe_agent_options",
    {
      agentType,
      workingDir: workingDir ?? null,
      configValues: configValues ?? null,
      agentInstance: agentInstance ?? null,
      newSession,
    },
    { timeoutMs: 70_000 }
  )
}

// ───────────────────────────────────────────────────────────────────────────
// Backup & restore
// ───────────────────────────────────────────────────────────────────────────

export interface BackupManifestEntry {
  path: string
  size: number
  sha256: string
}

/** How badly one third-party SQLite store degraded during backup. */
export type SqliteDegradation =
  | "recoveredOnCopy"
  | "bareFileOnly"
  | "notArchived"

export interface DegradedSqlite {
  agent: string
  archivePath: string
  level: SqliteDegradation
}

export interface BackupManifest {
  formatVersion: number
  kind: string
  createdAt: string
  appVersion: string
  latestMigration: string
  runtime: string
  includesExternalTranscripts: boolean
  includesSecrets: boolean
  /** Which codeg-owned sections this archive claims to manage. */
  managedSections?: string[] | null
  /** Stores that could not be snapshotted cleanly. */
  degradedSqlite?: DegradedSqlite[]
  entries: BackupManifestEntry[]
}

export type BackupPhase =
  | "snapshotting"
  | "archiving"
  | "encrypting"
  | "decrypting"
  | "extracting"
  | "verifying"
  | "swapping"
  | "done"
  | "cancelled"
  | "error"

export interface BackupProgress {
  opId: string
  phase: BackupPhase
  processedBytes: number
  totalBytes: number | null
  currentPath?: string | null
  error?: string | null
}

export interface BackupPreview {
  encrypted: boolean
  needsPassphrase: boolean
  manifest?: BackupManifest | null
  compatible: boolean
  rejectReason?: string | null
}

/** Why an archive entry was refused outright (the live file was untouched). */
export type ExternalRefusalReason = "legacyUnprovableSqlitePair"

export interface RefusedExternal {
  archivePath: string
  targetPath: string
  reason: ExternalRefusalReason
}

export type ExternalDowngradeReason = "agentsRunning"

export interface ExternalDowngrade {
  reason: ExternalDowngradeReason
  agents: string[]
  path: string
}

export interface StagedRestore {
  stagingDir: string
  manifest: BackupManifest
  restoredExternalPath?: string | null
  skippedConflicts: string[]
  refusedExternal?: RefusedExternal[]
  /**
   * Archive files not restored because their names can't be file names on
   * this system (a Linux backup restored on Windows), as the archive names
   * them. Absent when there were none.
   */
  skippedUnsupportedNames?: string[]
  /** Set when the requested external mode could not be honored. */
  externalDowngraded?: ExternalDowngrade | null
}

/** A pre-restore safety snapshot the user can inspect or roll back to. */
export interface SafetySnapshot {
  id: string
  path: string
  createdAt?: string | null
  sizeBytes: number
  rollbackSupported: boolean
}

/** Where (if anywhere) external agent transcripts are restored. */
export type ExternalRestoreMode =
  | { mode: "skip" }
  | { mode: "side_location" }
  | { mode: "original_locations"; on_conflict: "overwrite" | "skip_existing" }

export interface BackupExportOptions {
  includeExternalTranscripts: boolean
  passphrase?: string | null
}

/**
 * Subscribe to backup/restore progress. Works in both runtimes: the backend
 * emits through the unified event bridge (Tauri webview + WS broadcaster).
 */
export async function listenBackupProgress(
  handler: (event: BackupProgress) => void
): Promise<() => void> {
  return getTransport().subscribe<BackupProgress>("backup://progress", handler)
}

export async function cancelBackup(opId: string): Promise<boolean> {
  return getTransport().call<boolean>("backup_cancel", { opId })
}

/** Desktop export: native save dialog → write the archive to the chosen path. */
export async function exportBackupDesktop(
  opts: BackupExportOptions
): Promise<BackupManifest | null> {
  const { save } = await import("@tauri-apps/plugin-dialog")
  const encrypted = !!opts.passphrase
  const ext = encrypted ? "codegbak" : "codeg.zip"
  const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-")
  const destPath = await save({
    defaultPath: `codeg-backup-${stamp}.${ext}`,
    filters: [{ name: "Codeg backup", extensions: [ext] }],
  })
  if (!destPath) return null
  return getTransport().call<BackupManifest>("backup_create", {
    options: {
      includeExternalTranscripts: opts.includeExternalTranscripts,
      passphrase: opts.passphrase ?? null,
    },
    destPath,
  })
}

// Backup create/inspect/stage can legitimately run far longer than the
// default 60s web transport timeout (large archives, encrypted decrypt,
// extract+verify). Use a very generous client bound so the UI doesn't abort
// while the backend is still working (and possibly committing a restore).
const BACKUP_LONG_CALL_TIMEOUT_MS = 60 * 60_000

export interface BackupTicketResult {
  url: string
  filename: string
  /** Stores that could not be snapshotted cleanly. The desktop path reads
   *  these off the returned manifest; the web path has no manifest, so the
   *  ticket carries them. */
  degradedSqlite: DegradedSqlite[]
}

/** Web export: build server-side, then trigger a browser download via ticket. */
export async function exportBackupWeb(
  opts: BackupExportOptions
): Promise<BackupTicketResult> {
  const ticket = await getTransport().call<BackupTicketResult>(
    "backup_create_ticket",
    {
      includeExternalTranscripts: opts.includeExternalTranscripts,
      passphrase: opts.passphrase ?? null,
    },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
  const a = document.createElement("a")
  a.href = `${window.location.origin}${ticket.url}`
  a.download = ticket.filename
  document.body.appendChild(a)
  a.click()
  a.remove()
  return ticket
}

/** Web restore step 1: upload the archive once; returns an opaque upload id. */
export async function uploadBackupWeb(
  file: File,
  onProgress?: (loaded: number, total: number) => void
): Promise<string> {
  if (isRelayEmbedded()) {
    // Inside the relay Shell: the Shell streams the archive through its
    // tunnel (an archive over its per-file limit is refused up front).
    const res = await relayUploadJson<{ uploadId: string }>({
      path: "/api/backup_upload",
      files: [{ field: "file", file }],
      onProgress,
    })
    return res.uploadId
  }
  return new Promise<string>((resolve, reject) => {
    const token = getCodegToken()
    const xhr = new XMLHttpRequest()
    xhr.open("POST", `${window.location.origin}/api/backup_upload`)
    for (const [name, value] of Object.entries(codegAuthHeaders(token))) {
      xhr.setRequestHeader(name, value)
    }
    if (onProgress) {
      xhr.upload.onprogress = (event) => {
        if (event.lengthComputable) onProgress(event.loaded, event.total)
      }
    }
    xhr.onload = () => {
      if (xhr.status === 401) {
        notifyWebUnauthorized(
          unauthorizedSource(xhr.getResponseHeader("www-authenticate"))
        )
        reject(new Error("Unauthorized"))
        return
      }
      if (xhr.status < 200 || xhr.status >= 300) {
        let err: unknown
        try {
          err = JSON.parse(xhr.responseText) as unknown
        } catch {
          err = { code: "network_error", message: `HTTP ${xhr.status}` }
        }
        reject(err)
        return
      }
      try {
        const res = JSON.parse(xhr.responseText) as { uploadId: string }
        resolve(res.uploadId)
      } catch (e) {
        reject(e instanceof Error ? e : new Error(String(e)))
      }
    }
    xhr.onerror = () => reject(new Error("Network error during upload"))
    const form = new FormData()
    form.append("file", file, file.name)
    xhr.send(form)
  })
}

/**
 * A decrypted archive parked under the data dir, reused by the conflict scan
 * and by staging. `sourceId` is absent when the archive is encrypted and no
 * usable passphrase was given — prompt and prepare again.
 */
export interface PreparedBackupSource {
  sourceId?: string | null
  preview: BackupPreview
}

/** Restore step 1 (desktop: by path) — decrypt once, preview, get a handle. */
export async function prepareBackupSourceDesktop(
  srcPath: string,
  passphrase?: string | null
): Promise<PreparedBackupSource> {
  return getTransport().call<PreparedBackupSource>(
    "backup_prepare_source",
    { srcPath, passphrase: passphrase ?? null },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
}

/** Restore step 1 (web: by upload id). */
export async function prepareBackupSourceWeb(
  uploadId: string,
  passphrase?: string | null
): Promise<PreparedBackupSource> {
  return getTransport().call<PreparedBackupSource>(
    "backup_prepare_source",
    { uploadId, passphrase: passphrase ?? null },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
}

/**
 * Drop a prepared source. Safe to call on an already-released handle, and safe
 * to skip — an abandoned source is reaped on idle and at startup — but calling
 * it removes the decrypted archive immediately.
 */
export async function releaseBackupSource(sourceId: string): Promise<boolean> {
  return getTransport().call<boolean>("backup_release_source", { sourceId })
}

/** Stage a restore (desktop). Applied on next app start. */
export async function stageRestoreDesktop(args: {
  sourceId: string
  externalMode?: ExternalRestoreMode | null
}): Promise<StagedRestore> {
  return getTransport().call<StagedRestore>(
    "backup_restore_stage",
    {
      sourceId: args.sourceId,
      externalMode: args.externalMode ?? null,
    },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
}

export interface StageRestoreWebResult {
  needsRestart: boolean
  restartDelayMs: number
  staged: StagedRestore
}

/** Stage a restore (web). Applied on next server start. */
export async function stageRestoreWeb(args: {
  sourceId: string
  externalMode?: ExternalRestoreMode | null
}): Promise<StageRestoreWebResult> {
  return getTransport().call<StageRestoreWebResult>(
    "backup_restore_stage",
    {
      sourceId: args.sourceId,
      externalMode: args.externalMode ?? null,
    },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
}

export interface ExternalConflict {
  agent: string
  archivePath: string
  targetPath: string
  targetSize?: number | null
}

/** Scan a backup for external transcripts whose live target already exists. */
export async function scanExternalConflicts(
  sourceId: string
): Promise<ExternalConflict[]> {
  return getTransport().call<ExternalConflict[]>(
    "backup_scan_external_conflicts",
    { sourceId },
    { timeoutMs: BACKUP_LONG_CALL_TIMEOUT_MS }
  )
}

/**
 * Agents connected right now. Advisory only — the actual guarantee is a lock
 * the backend takes before it writes, which downgrades to the side location
 * rather than failing.
 */
export async function backupActiveAgents(): Promise<string[]> {
  return getTransport().call<string[]>("backup_active_agents", {})
}

/** Pre-restore safety snapshots still on disk, newest first. */
export async function listSafetySnapshots(): Promise<SafetySnapshot[]> {
  return getTransport().call<SafetySnapshot[]>(
    "backup_list_safety_snapshots",
    {}
  )
}

/** Stage a rollback to a safety snapshot; applied on the next start. */
export async function rollbackToSnapshot(snapshotId: string): Promise<unknown> {
  return getTransport().call("backup_rollback", { snapshotId })
}

/**
 * Discard a staged restore that was never applied. The escape hatch when the
 * restart after staging never happened and every retry hits `alreadyPending`.
 */
export async function discardPendingRestore(): Promise<boolean> {
  return getTransport().call<boolean>("backup_discard_pending", {})
}

// ── Forge workbench (Issues/PR) ────────────────────────────────────────────

/** The folder's `origin` remote parsed into forge coordinates, if any. */
export async function folderForgeRemote(
  folderId: number
): Promise<ForgeRemote | null> {
  return getTransport().call("folder_forge_remote", { folderId })
}

/** Everything the client gets to decide about a list request. The REPOSITORY
 *  is deliberately absent: the backend derives it from the folder's own remote,
 *  so there is nothing here to claim (see `commands/forge.rs`). */
export interface ForgeListQuery {
  tab: ForgeTab
  state?: "open" | "closed" | "all"
  assignedMe?: boolean
  /** Label names, ANDed by both forges. */
  labels?: string[]
  /** Free text over title and description. Treated as TEXT, not query syntax. */
  search?: string | null
  sort?: ForgeSort
  /** 1-based. Both forges paginate by offset; the backend clamps. */
  page?: number
  perPage?: number
  accountId?: string | null
}

export async function forgeListIssues(
  folderId: number,
  query: ForgeListQuery
): Promise<ForgeIssueList> {
  return getTransport().call("forge_list_issues", {
    folderId,
    query: {
      tab: query.tab,
      state: query.state ?? "open",
      assignedMe: query.assignedMe ?? false,
      labels: query.labels ?? [],
      search: query.search ?? null,
      sort: query.sort ?? "newest",
      page: query.page ?? 1,
      perPage: query.perPage ?? DEFAULT_FORGE_PAGE_SIZE,
      accountId: query.accountId ?? null,
    },
  })
}

/** One issue, read in full — its description included.
 *
 *  CNB's issue LIST omits the body (its pull list carries one), so the detail
 *  panel asks for the item itself the moment it opens — one request, paid only
 *  for the item somebody is reading, the same trade the comment thread makes.
 *  No other forge takes this path: their list rows already carry the body. */
export async function forgeIssueDetail(
  folderId: number,
  number: number,
  accountId?: string | null
): Promise<ForgeIssueRow> {
  return getTransport().call("forge_issue_detail", {
    folderId,
    number,
    accountId: accountId ?? null,
  })
}

/** Download to the backend cache; render its binary resource URL. */
export async function forgeReadImage(
  folderId: number,
  uploadPath: string,
  accountId?: string | null
): Promise<ForgeImage> {
  const connectionId = getActiveRemoteConnectionId()
  const baseUrl = getServerBaseUrl()
  const image = await getTransport().call<ForgeImage>("forge_read_image", {
    folderId,
    uploadPath,
    accountId: accountId ?? null,
  })
  if (connectionId != null) {
    // Preserve the remote connection's custom auth headers and support HTTP
    // remote servers: Rust copies the binary into this desktop's cache.
    try {
      return await getShellTransport().call<ForgeImage>(
        "remote_cache_forge_image",
        { connectionId, url: image.url }
      )
    } catch (error) {
      if (isRemoteAuthenticationFailed(error)) {
        notifyRemoteDesktopUnauthorized()
      }
      throw error
    }
  }
  return isDesktop() ? image : { ...image, url: `${baseUrl}${image.url}` }
}

/** Everything a COUNT may be narrowed by. No page and no order: neither can
 *  change the number, which is what lets the switcher survive a page turn
 *  without spending a request. */
export interface ForgeCountFilters {
  state?: "open" | "closed" | "all"
  assignedMe?: boolean
  labels?: string[]
  search?: string | null
  accountId?: string | null
}

/** One tab's count — a badge on the workbench's switcher — or null when the
 *  forge declines to count, the probe fails, or GitHub calls the search
 *  incomplete.
 *
 *  Ask only for the tab you are NOT showing. The visible tab's count already
 *  came back inside its own list response, and re-asking would make every
 *  filter change cost three search calls against a quota of thirty a MINUTE. */
export async function forgeTabCount(
  folderId: number,
  tab: ForgeTab,
  filters: ForgeCountFilters = {}
): Promise<number | null> {
  return getTransport().call("forge_tab_count", {
    folderId,
    tab,
    filters: {
      state: filters.state ?? "open",
      assignedMe: filters.assignedMe ?? false,
      labels: filters.labels ?? [],
      search: filters.search ?? null,
      accountId: filters.accountId ?? null,
    },
  })
}

/** The repository's labels, for the workbench's label filter. Its own call
 *  (and its own cache in the page): labels change far more slowly than the
 *  list, and on GitHub this runs on the core quota rather than search's
 *  30-per-minute one. */
export async function forgeListLabels(
  folderId: number,
  accountId?: string | null
): Promise<ForgeLabelList> {
  return getTransport().call("forge_list_labels", {
    folderId,
    accountId: accountId ?? null,
  })
}

/** Which item's discussion, and which page of it. As with `ForgeListQuery`,
 *  the repository is deliberately absent — the backend derives it from the
 *  folder's own remote. */
export interface ForgeCommentQuery {
  /** "issue" | "pr". Picks the COLLECTION on GitLab; GitHub serves both from
   *  its issue-comments endpoint. */
  kind: "issue" | "pr"
  /** The item's own number (`iid` on GitLab). */
  number: number
  /** 1-based; the backend clamps. */
  page?: number
  perPage?: number
  accountId?: string | null
}

/** One page of a work item's comments, oldest first.
 *
 *  Its own call rather than part of the list: a thread is one request per ITEM,
 *  and a list page holds thirty of them whose reader opens at most one. On
 *  GitHub it runs on the core quota (5000/hour) rather than search's
 *  30-per-minute one, so opening panel after panel cannot starve the list. */
export async function forgeListComments(
  folderId: number,
  query: ForgeCommentQuery
): Promise<ForgeCommentList> {
  return getTransport().call("forge_list_comments", {
    folderId,
    filters: {
      kind: query.kind,
      number: query.number,
      page: query.page ?? 1,
      perPage: query.perPage ?? DEFAULT_FORGE_COMMENT_PAGE_SIZE,
      accountId: query.accountId ?? null,
    },
  })
}

/**
 * Post one comment, and get back the comment as the FORGE stored it.
 *
 * The result is what the thread appends — not the text that was sent. They
 * differ in every field that matters: the id (the React key, and the handle
 * that de-duplicates it when the next page arrives), the author as the forge
 * resolved it from the token, the timestamp and the permalink.
 *
 * Never retried: a retried POST posts twice, and a thread other people read is
 * the wrong place to be approximately once.
 */
export async function forgeCreateComment(
  folderId: number,
  draft: {
    kind: "issue" | "pr"
    number: number
    body: string
    accountId?: string | null
  }
): Promise<ForgeComment> {
  return getTransport().call("forge_create_comment", {
    folderId,
    draft: {
      kind: draft.kind,
      number: draft.number,
      body: draft.body,
      accountId: draft.accountId ?? null,
    },
  })
}

/**
 * Close or reopen one item, and get back the row the forge now serves.
 *
 * The returned row is the point: flipping `state` locally would be a guess.
 * The item may have been closed in the browser a moment ago, a lock may have
 * refused the write, and on GitHub a pull request merged in between comes back
 * `merged` rather than `closed`.
 */
export async function forgeSetItemState(
  folderId: number,
  request: {
    kind: "issue" | "pr"
    number: number
    action: ForgeStateAction
    accountId?: string | null
  }
): Promise<ForgeIssueRow> {
  return getTransport().call("forge_set_item_state", {
    folderId,
    request: {
      kind: request.kind,
      number: request.number,
      action: request.action,
      accountId: request.accountId ?? null,
    },
  })
}

/** Open a new issue on the folder's repository. As everywhere else on this
 *  surface, the repository is derived from the folder's own remote — there is
 *  no field here to point this account's token at somewhere else. */
export async function forgeCreateIssue(
  folderId: number,
  draft: {
    title: string
    body?: string | null
    labels?: string[]
    accountId?: string | null
  }
): Promise<ForgeIssueRow> {
  return getTransport().call("forge_create_issue", {
    folderId,
    draft: {
      title: draft.title,
      body: draft.body ?? null,
      labels: draft.labels ?? [],
      accountId: draft.accountId ?? null,
    },
  })
}

/** One proposed change's branches, size, mergeability and CI. Asked only when
 *  the panel opens on a PULL REQUEST — a list page holds thirty rows whose
 *  reader opens at most one, so folding this into every row would spend its
 *  requests on rows nobody looks at. */
export async function forgeChangeDetail(
  folderId: number,
  number: number,
  accountId?: string | null
): Promise<ForgeChangeDetail> {
  return getTransport().call("forge_change_detail", {
    folderId,
    query: { number, accountId: accountId ?? null },
  })
}

/** CI summaries for one page of proposed changes — the list rows' marks.
 *  Asked AFTER the list has drawn, and never an error the page shows: a forge
 *  that cannot answer comes back `available: false`, which draws nothing. */
export async function forgeCheckSummaries(
  folderId: number,
  numbers: number[],
  accountId?: string | null
): Promise<ForgeCheckSummaryList> {
  return getTransport().call("forge_check_summaries", {
    folderId,
    query: { numbers, accountId: accountId ?? null },
  })
}

/** Approve the workflow runs held on a pull request (GitHub). `headSha` is the
 *  commit the person reviewed: the backend refuses if the change has moved on
 *  since, rather than approving a push nobody looked at. */
export async function forgeApproveWorkflows(
  folderId: number,
  number: number,
  headSha: string,
  accountId?: string | null
): Promise<ForgeApproveResult> {
  return getTransport().call("forge_approve_workflows", {
    folderId,
    request: { number, headSha, accountId: accountId ?? null },
  })
}

/** One page of the files a proposed change touches. Paths and counters only —
 *  reading the diff itself is what the task worktree and the app's diff view
 *  are for. */
export async function forgeChangeFiles(
  folderId: number,
  query: {
    number: number
    page?: number
    perPage?: number
    accountId?: string | null
  }
): Promise<ForgeChangedFileList> {
  return getTransport().call("forge_change_files", {
    folderId,
    query: {
      number: query.number,
      page: query.page ?? 1,
      perPage: query.perPage ?? DEFAULT_FORGE_FILES_PAGE_SIZE,
      accountId: query.accountId ?? null,
    },
  })
}

/** Who a comment on this folder's repository would be posted as.
 *
 *  The panel cannot work this out: which stored account serves a folder is
 *  decided in the backend, from the origin remote's HOST and an optional
 *  pinned account, so reading "the default account" out of the settings list
 *  would name the wrong person on every folder that is not on it.
 *
 *  Local — it reads stored settings and sends nothing to the forge. */
export async function forgeIdentity(
  folderId: number,
  accountId?: string | null
): Promise<ForgeIdentity> {
  return getTransport().call("forge_identity", {
    folderId,
    accountId: accountId ?? null,
  })
}

/** Which merge methods the folder's repository permits.
 *
 *  A REPOSITORY fact, not a change's — which is why it is not a field on
 *  `forgeChangeDetail`: folding it in would spend a request on every change
 *  opened merely to read it. Asked once, when the panel is about to draw the
 *  merge button. */
export async function forgeMergeOptions(
  folderId: number,
  accountId?: string | null
): Promise<ForgeMergeOptions> {
  return getTransport().call("forge_merge_options", {
    folderId,
    accountId: accountId ?? null,
  })
}

/** Land one proposed change, and get back the row the forge now serves.
 *
 *  The returned row is the point, as it is for `forgeSetItemState`: GitHub has
 *  no merged STATE (a merged pull request reports `closed`, and only
 *  `merged_at` tells them apart), so a local guess would paint a change that
 *  just landed as one somebody abandoned.
 *
 *  `null` means IT MERGED AND THE ROW COULD NOT BE READ BACK — GitHub's merge
 *  response does not contain the pull request, so the row costs a second
 *  request that can fail on its own. It is emphatically not a failure: the
 *  change is on the base branch, and reporting one would invite somebody to run
 *  an irreversible operation twice.
 *
 *  `headSha` is the commit the caller was looking at. Both forges refuse with a
 *  409 when the branch has moved since, which is the point of sending it: the
 *  panel decided with a diff, a file list and a set of checks that all describe
 *  ONE commit. */
export async function forgeMergeChange(
  folderId: number,
  request: {
    number: number
    method: ForgeMergeMethod
    headSha?: string | null
    accountId?: string | null
  }
): Promise<ForgeIssueRow | null> {
  return getTransport().call("forge_merge_change", {
    folderId,
    request: {
      number: request.number,
      method: request.method,
      headSha: request.headSha ?? null,
      accountId: request.accountId ?? null,
    },
  })
}

/** Trigger a work task from an issue. Duplicate / folder-mismatch come back
 *  as discriminated outcomes for the dialog to act on, not as errors. */
export async function workTaskCreateFromForge(
  draft: ForgeTaskDraftInput
): Promise<ForgeCreateResult> {
  return getTransport().call("work_task_create_from_forge", { draft })
}

/** One task for several related issues — see `ForgeIssuesTaskDraftInput`. */
export async function workTaskCreateFromForgeIssues(
  draft: ForgeIssuesTaskDraftInput
): Promise<ForgeIssuesCreateResult> {
  return getTransport().call("work_task_create_from_forge_issues", { draft })
}

/** Latest task per source key (any state) — drives the row chips. */
export async function workTaskLookupBySource(
  sourceKeys: string[]
): Promise<ForgeTaskLink[]> {
  return getTransport().call("work_task_lookup_by_source", { sourceKeys })
}

/** The repository panel's preferences, every scope at once. Read once per page
 *  mount (and again after the settings dialog saves) rather than per trigger:
 *  the trigger dialog opens from a row click and must not wait on a round trip
 *  to draw. */
export async function forgeSettingsGet(): Promise<ForgeSettingsStore> {
  return getTransport().call("forge_settings_get", {})
}

/**
 * Save ONE scope and get back every scope as stored — trimmed, with blank
 * instructions dropped.
 *
 * `folderId = null` writes the global row. `settings = null` drops a folder's
 * own row so it follows the global one again, which is how "use global
 * defaults" saves (the global row itself cannot be dropped — there is nothing
 * behind it).
 */
export async function forgeSettingsSet(
  folderId: number | null,
  settings: ForgePanelSettings | null
): Promise<ForgeSettingsStore> {
  return getTransport().call("forge_settings_set", { folderId, settings })
}

/** Where auto-processing stands for one folder: the last scan's report, the
 *  next scheduled scan, the last webhook delivery. */
export async function forgeAutoStatus(
  folderId: number
): Promise<ForgeAutoStatus> {
  return getTransport().call("forge_auto_status", { folderId })
}

/** Scan one folder now with its SAVED rules, and get back what the scan did.
 *  Resolves once the scan has finished. */
export async function forgeAutoScanNow(
  folderId: number
): Promise<ForgeAutoScanReport> {
  return getTransport().call("forge_auto_scan_now", { folderId })
}
