import type { ConversationFolderPickerOverride } from "@/components/chat/conversation-context-bar"
import type { ReactNode } from "react"
import { useMemo } from "react"
import type {
  AgentType,
  ConnectionStatus,
  PromptCapabilitiesInfo,
  PromptDraft,
  PromptHandle,
  PromptInputBlock,
  SessionConfigOptionInfo,
  SessionFailureRecord,
  SessionModeInfo,
  AvailableCommandInfo,
  RemoteControlInfo,
} from "@/lib/types"
import { ComposerStatusStrips } from "@/components/chat/composer-status-strips"
import { RemoteControlStrip } from "@/components/chat/remote-control-strip"
import type { ClaudeApiRetryState } from "@/contexts/acp-connections-context"
import type { QueuedMessage } from "@/hooks/use-message-queue"
import type { ComposerAgentPicker } from "@/components/chat/settings-agent-rail"
import { ChatInput } from "@/components/chat/chat-input"
import { ChatWidthHandles } from "@/components/chat/chat-width-handles"
import { CHAT_DOCK_PX, chatGutterStyle } from "@/lib/chat-content-width"
import { cn } from "@/lib/utils"
import type { ComposerInjectContent } from "@/components/chat/message-input"
import {
  RequestCard,
  type RequestAnswerer,
} from "@/components/chat/connection-blocking-prompts"
import { MarkdownImageProvider } from "@/components/ai-elements/markdown-local-image"
import type { AgentRequest } from "@/lib/agent-contract"
import { blockingPrompts } from "@/lib/blocking-prompts"
import { isFreeTextQuestion } from "@/lib/permission-request"

interface ConversationShellProps {
  status: ConnectionStatus | null
  promptCapabilities: PromptCapabilitiesInfo
  defaultPath?: string
  agentName?: string
  /** The in-flight retry line under the composer (see
   *  `ComposerStatusStrips`). The session's errors are notifications, raised by
   *  the connections provider — none is drawn here. */
  claudeApiRetry: ClaudeApiRetryState | null
  /** AIR typed session failures for this connection (active + resolved); the
   *  dock draws only the in-flight retry incidents. Omit/empty renders
   *  nothing. */
  sessionFailures?: SessionFailureRecord[]
  /** Closes an incident strip, taking every record it stands for. Passed for
   *  every surface with a live store — dismissing is client-local, so viewers
   *  get it too. */
  onSessionFailureDismiss?: (ids: string[]) => void
  /** Claude Code's Remote Control while it is on; its strip shows the
   *  session's link and QR code. Omit/`null` renders nothing. */
  remoteControl?: RemoteControlInfo | null
  /** Turns Remote Control off (sends `/remote-control off`). Omitted for
   *  surfaces without a connection of their own — the button is then hidden. */
  onRemoteControlOff?: () => void
  /** The conversation's open requests, oldest first (`selectOpenRequests`):
   *  the approval, question, plan, form and link cards above the composer.
   *  A card goes when its request is resolved or withdrawn, never on its own
   *  click. */
  requests?: readonly AgentRequest[]
  /** The runtime conversation they are open in — where an approval's card
   *  reads the tool call it is about. */
  requestConversationId?: number | null
  /** Answer one (`respondToRequest` on the conversation's connection). A
   *  returned promise gives the card its in-flight state and inline failure. */
  onRespondRequest?: RequestAnswerer
  onFocus: () => void
  /** Pass-through: see `MessageInput.onSend`. */
  onSend: (draft: PromptDraft, modeId?: string | null) => unknown
  onCancel: () => void
  /** Pass-through: see `MessageInput.isAdmitting`. */
  admitting?: boolean
  children: ReactNode
  modes?: SessionModeInfo[]
  configOptions?: SessionConfigOptionInfo[]
  modeLoading?: boolean
  configOptionsLoading?: boolean
  selectorsLoading?: boolean
  selectedModeId?: string | null
  onModeChange?: (modeId: string) => void
  onConfigOptionChange?: (configId: string, valueId: string) => void
  /** The agent of the session: whose requests are shown. */
  agentType?: AgentType | null
  /** Pass-through: see `ChatInput.nextAgent`. */
  nextAgent?: AgentType | null
  /** Pass-through: see `MessageInput.agentPicker`. */
  agentPicker?: ComposerAgentPicker | null
  /** Pass-through: see `ChatInput.notices`. */
  notices?: ReactNode
  availableCommands?: AvailableCommandInfo[] | null
  /** The prompt the agent predicts the user will send next; the empty
   *  composer offers it (see `MessageInput.promptSuggestion`). */
  promptSuggestion?: string | null
  /** Pass-through: see `MessageInput.onSendHeld`. */
  onSendHeld?: (send: () => void) => void
  /** Pass-through: see `MessageInput.onAttachmentsHeld`. */
  onAttachmentsHeld?: (send: () => void) => void
  attachmentTabId?: string | null
  /** Pass-through: see `MessageInput`. */
  folderPickerOverride?: ConversationFolderPickerOverride
  draftStorageKey?: string | null
  /** Pass-through: see `MessageInput.getSentHistory`. */
  getSentHistory?: () => string[]
  hideInput?: boolean
  /** Optional banner rendered in the composer dock, where the input sits.
   *  Used with `hideInput` to explain WHY the composer is unavailable (e.g.
   *  the agent failed to load this session) without hijacking the message
   *  area above. Renders nothing when omitted. */
  composerBanner?: ReactNode
  /** Optional read-only live-feedback notes list rendered just above the
   *  composer (see `FeedbackNotesDisplay`). Renders nothing when there are no
   *  notes for the current turn. */
  feedbackList?: ReactNode
  /** Open the live-feedback dialog from the composer "+" menu (hidden when
   *  omitted / feature off). */
  onAddFeedback?: () => void
  /** Grey out the live-feedback "+" entry when a note can't be sent right now. */
  feedbackAddDisabled?: boolean
  isActive?: boolean
  /** Show the composer's flowing active-session border (tiled multi-session
   *  active tab only). Threaded straight through to the composer. */
  showActiveFlow?: boolean
  queue?: QueuedMessage[]
  /** Pass-through: see `MessageInput.onEnqueue` (the third argument carries
   *  the handle of a prompt the backend holds). */
  onEnqueue?: (
    draft: PromptDraft,
    modeId: string | null,
    opts?: { promptHandle?: PromptHandle | null }
  ) => void
  onQueueReorder?: (items: QueuedMessage[]) => void
  onQueueEdit?: (id: string) => void
  onQueueDelete?: (id: string) => void
  /** Insert one queued item into the RUNNING turn over the session's
   *  live-feedback channel; threaded straight through to the composer's
   *  queue list. See `ChatInputProps.onQueueSteer`. */
  onQueueSteer?: (id: string) => Promise<void> | void
  editingItemId?: string | null
  editingDraftText?: string | null
  editingDraftBlocks?: PromptInputBlock[] | null
  isEditingQueueItem?: boolean
  onSaveQueueEdit?: (draft: PromptDraft) => void
  onCancelQueueEdit?: () => void
  /** Send the draft into the RUNNING turn over the session's live-feedback
   *  channel. Present only for sessions with a working delivery channel;
   *  threaded straight through to the composer. `blocks` carries the full
   *  draft when it holds more than plain text (image attachments, file
   *  badges); `text` stays the recorded/display form. Must stay in sync with
   *  `MessageInputProps.onSteer` — the optional second parameter makes a
   *  stale one-arg declaration here assignable, so tsc would NOT catch a
   *  wrapper that silently drops the blocks. */
  onSteer?: (text: string, blocks?: PromptInputBlock[]) => Promise<void>
  /** Which channel `onSteer` rides (picks the composer's honest copy);
   *  threaded straight through. See `MessageInput`. */
  steerChannel?: "native" | "pull"
  /** Optional banner pinned to the top of the panel, above the message area
   *  (e.g. the "restart to apply" config-stale banner). Renders nothing when
   *  omitted. */
  topBanner?: ReactNode
  /** Content pushed into the docked composer from outside it — currently a
   *  quoted transcript selection. Cleared by the host via `onInjectConsumed`
   *  once the composer has taken it. */
  injectContent?: ComposerInjectContent | null
  onInjectConsumed?: () => void
  /** Pass-through: see `MessageInput.conversationId`. */
  conversationId?: number | null
  /** Give the chat column drag handles on its edges (`ChatWidthHandles`) and
   *  the window-edge gutter they need. Only for the conversation tab: a canvas
   *  card renders this shell inside the board's zoom transform, where the
   *  handles' layout maths would be off by the zoom factor, and a card has no
   *  window edge to keep clear. */
  resizableWidth?: boolean
}

/** A shell with no way to answer (no connection): the card shows the
 *  failure inline. */
const noAnswerer: RequestAnswerer = () =>
  Promise.reject(new Error("no connection to answer the request on"))

export function ConversationShell({
  status,
  promptCapabilities,
  defaultPath,
  agentName,
  claudeApiRetry,
  sessionFailures,
  onSessionFailureDismiss,
  remoteControl,
  onRemoteControlOff,
  requests,
  requestConversationId = null,
  onRespondRequest,
  onFocus,
  onSend,
  onCancel,
  admitting = false,
  children,
  modes,
  configOptions,
  modeLoading = false,
  configOptionsLoading = false,
  selectorsLoading = false,
  selectedModeId,
  onModeChange,
  onConfigOptionChange,
  agentType,
  nextAgent,
  agentPicker,
  notices,
  availableCommands,
  promptSuggestion,
  onSendHeld,
  onAttachmentsHeld,
  attachmentTabId,
  folderPickerOverride,
  draftStorageKey,
  getSentHistory,
  hideInput = false,
  composerBanner,
  feedbackList,
  onAddFeedback,
  feedbackAddDisabled,
  isActive,
  showActiveFlow,
  queue,
  onEnqueue,
  onQueueReorder,
  onQueueEdit,
  onQueueDelete,
  onQueueSteer,
  editingItemId,
  editingDraftText,
  editingDraftBlocks,
  isEditingQueueItem,
  onSaveQueueEdit,
  onCancelQueueEdit,
  onSteer,
  steerChannel,
  topBanner,
  injectContent,
  onInjectConsumed,
  conversationId,
  resizableWidth = false,
}: ConversationShellProps) {
  const prompts = useMemo(
    () => blockingPrompts(requests, requestConversationId),
    [requests, requestConversationId]
  )
  const respond = onRespondRequest ?? noAnswerer
  const freeTextQuestion =
    prompts?.question?.type === "question" &&
    isFreeTextQuestion(prompts.question)
  const card = (request: AgentRequest, queued = 0) => (
    <RequestCard
      key={request.request_id}
      request={request}
      conversationId={requestConversationId}
      onRespond={respond}
      agentType={agentType}
      queued={queued}
    />
  )

  return (
    // The gutter keeps the chat column (transcript and composer alike) off
    // the window edge, so its width handles stay grabbable at any width. It
    // comes with the `chat-shell` container: a narrow one drops the column's
    // own padding for the gutter (`CHAT_DOCK_PX`, `THREAD_ROW`), which without
    // a gutter (the phone UI, a canvas card) would leave no margin at all.
    <div
      className={cn(
        "relative flex h-full min-h-0 flex-col",
        // In a short split row, scroll the permission card before it
        // pushes the composer below the divider.
        prompts?.permission &&
          "[.stacked-ask_&>[data-decor-part=notice]]:max-h-1/2 [.stacked-ask_&>[data-decor-part=notice]]:overflow-y-auto",
        resizableWidth && "@container/chat-shell"
      )}
      style={resizableWidth ? chatGutterStyle : undefined}
    >
      {topBanner}

      {/* Above the transcript, not down in the composer dock: Remote Control
          is the session's standing state, and pinning it here keeps it still
          while the messages scroll under it. The dock below is for things that
          come and go with the turn or the connection
          (`ComposerStatusStrips`). Work running past a turn — background
          tasks, sub-agents, agents it started — is the transcript's live activity
          row's "N running" (`MessageListView`'s `liveRuns`). */}
      {remoteControl && (
        <RemoteControlStrip
          remoteControl={remoteControl}
          onTurnOff={onRemoteControlOff}
          canTurnOff={status === "connected"}
        />
      )}

      <div className={cn("flex-1 min-h-0", resizableWidth && "relative")}>
        {children}
        {resizableWidth && <ChatWidthHandles />}
      </div>

      {/* Below the transcript, so outside its image scope: a request or a
          plan names local images the way a reply does, against the same
          folder. */}
      {prompts?.permission && (
        <MarkdownImageProvider rootPath={defaultPath ?? null}>
          {card(prompts.permission, prompts.queued)}
        </MarkdownImageProvider>
      )}

      {prompts?.question && freeTextQuestion && card(prompts.question)}

      {/* Composer dock. The question, plan and form cards sit in normal flow
          just above the feedback list and input — like the approval card — so
          they shrink the message list instead of covering it, while staying
          aligned to the input width. Each is keyed on its request, so a new
          request always mounts a fresh card (in-flight state, feedback). */}
      <div>
        {prompts?.question && !freeTextQuestion && (
          <div className={cn("mx-auto w-full chat-content-w", CHAT_DOCK_PX)}>
            {card(prompts.question)}
          </div>
        )}
        {prompts?.plan && (
          <div className={cn("mx-auto w-full chat-content-w", CHAT_DOCK_PX)}>
            <MarkdownImageProvider rootPath={defaultPath ?? null}>
              {card(prompts.plan)}
            </MarkdownImageProvider>
          </div>
        )}
        {prompts?.form && (
          <div className={cn("mx-auto w-full chat-content-w", CHAT_DOCK_PX)}>
            <MarkdownImageProvider rootPath={defaultPath ?? null}>
              {card(prompts.form)}
            </MarkdownImageProvider>
          </div>
        )}

        {composerBanner && (
          <div
            className={cn("mx-auto w-full chat-content-w pb-2", CHAT_DOCK_PX)}
          >
            {composerBanner}
          </div>
        )}

        {!hideInput && feedbackList && (
          <div className={cn("mx-auto w-full chat-content-w", CHAT_DOCK_PX)}>
            {feedbackList}
          </div>
        )}

        {!hideInput && (
          <div className="mx-auto w-full chat-content-w">
            <ChatInput
              status={status}
              promptCapabilities={promptCapabilities}
              defaultPath={defaultPath}
              agentName={agentName}
              onFocus={onFocus}
              onSend={onSend}
              onCancel={onCancel}
              admitting={admitting}
              modes={modes}
              configOptions={configOptions}
              modeLoading={modeLoading}
              configOptionsLoading={configOptionsLoading}
              selectorsLoading={selectorsLoading}
              selectedModeId={selectedModeId}
              onModeChange={onModeChange}
              onConfigOptionChange={onConfigOptionChange}
              agentType={agentType}
              nextAgent={nextAgent}
              agentPicker={agentPicker}
              notices={notices}
              availableCommands={availableCommands}
              promptSuggestion={promptSuggestion}
              onSendHeld={onSendHeld}
              onAttachmentsHeld={onAttachmentsHeld}
              attachmentTabId={attachmentTabId}
              folderPickerOverride={folderPickerOverride}
              draftStorageKey={draftStorageKey}
              getSentHistory={getSentHistory}
              isActive={isActive}
              showActiveFlow={showActiveFlow}
              queue={queue}
              onEnqueue={onEnqueue}
              onQueueReorder={onQueueReorder}
              onQueueEdit={onQueueEdit}
              onQueueDelete={onQueueDelete}
              onQueueSteer={onQueueSteer}
              editingItemId={editingItemId}
              editingDraftText={editingDraftText}
              editingDraftBlocks={editingDraftBlocks}
              isEditingQueueItem={isEditingQueueItem}
              onSaveQueueEdit={onSaveQueueEdit}
              onCancelQueueEdit={onCancelQueueEdit}
              onSteer={onSteer}
              steerChannel={steerChannel}
              onAddFeedback={onAddFeedback}
              feedbackAddDisabled={feedbackAddDisabled}
              injectContent={injectContent}
              onInjectConsumed={onInjectConsumed}
              conversationId={conversationId}
            />
          </div>
        )}
      </div>

      <ComposerStatusStrips
        status={status}
        claudeApiRetry={claudeApiRetry}
        sessionFailures={sessionFailures}
        onSessionFailureDismiss={onSessionFailureDismiss}
      />
    </div>
  )
}
