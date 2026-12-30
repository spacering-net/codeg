"use client"

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import { isImeCompositionKey } from "@/lib/ime-composition"
import { Button } from "@/components/ui/button"
import {
  BookOpenText,
  Check,
  ChevronUp,
  ClipboardPaste,
  Clock,
  Copy,
  MessageSquareText,
  Scissors,
  Send,
  Square,
  TextSelect,
  X,
  Zap,
} from "lucide-react"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { cn, copyTextFromMenu } from "@/lib/utils"
import { useWebLinkDown } from "@/hooks/use-web-link"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { imageFilesFromClipboardApi } from "@/lib/clipboard-images"
import { toErrorMessage } from "@/lib/app-error"
import { isNoActiveTurnRejection } from "@/lib/turn-busy"
import {
  draftFromDisplayCopy,
  heldPromptOf,
  PromptDeniedError,
  type HeldPrompt,
} from "@/lib/extensions/acp-compat"
import { subscribeComposerDraft } from "@/lib/extensions/composer-draft"
import { buildSteerPayload } from "@/lib/prompt-draft"
import {
  stepComposerHistory,
  type HistoryDirection,
} from "@/lib/composer-history"
import { ServerFileBrowserDialog } from "@/components/shared/server-file-browser-dialog"
import { toast } from "sonner"
import type {
  AgentSkillItem,
  AgentType,
  AvailableCommandInfo,
  PromptCapabilitiesInfo,
  PromptDraft,
  PromptHandle,
  PromptInputBlock,
  SessionConfigOptionInfo,
  SessionModeInfo,
} from "@/lib/types"
import {
  ATTACH_FILE_TO_SESSION_EVENT,
  ATTACH_PAGE_TO_SESSION_EVENT,
  ATTACH_SESSION_TO_SESSION_EVENT,
  APPEND_TEXT_TO_SESSION_EVENT,
  type AttachFileToSessionDetail,
  type AttachPageToSessionDetail,
  type AttachSessionToSessionDetail,
  type AppendTextToSessionDetail,
} from "@/lib/session-attachment-events"
import {
  ConversationContextBar,
  ConversationFolderBranchPicker,
  useConversationFolderBranchPickerVisible,
  type ConversationFolderPickerOverride,
} from "@/components/chat/conversation-context-bar"
import { ComposerContextUsage } from "@/components/chat/composer-context-usage"
import { ComposerConnectionStatus } from "@/components/chat/composer-connection-status"
import { SessionSettingsPicker } from "@/components/chat/session-settings-picker"
import type { ComposerAgentPicker } from "@/components/chat/settings-agent-rail"
import { SourceMenuChip } from "@/components/chat/source-menu"
import {
  buildSessionSettings,
  type SessionSettingTarget,
} from "@/lib/session-settings"
import { useAgentSkills } from "@/hooks/use-agent-skills"
import { isPrimaryPointerCoarse } from "@/hooks/use-is-coarse-pointer"
import { useTouchMenuGuard } from "@/hooks/use-touch-selection-menu-guard"
import { useAgentVocabulary } from "@/hooks/use-agent-vocabulary"
import {
  clearMessageInputDraftV2,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
  setLiveComposerContent,
} from "@/lib/message-input-draft"
import { rankByTextMatch } from "@/lib/fuzzy-text-match"
import {
  RichComposer,
  type RichComposerHandle,
} from "@/components/chat/composer/rich-composer"
import {
  composerLeafText,
  docToPromptBlocks,
  serializeDocToDisplayText,
  serializeDocToText,
} from "@/components/chat/composer/to-prompt-blocks"
import { textToInlineContent } from "@/components/chat/composer/plain-text-content"
import {
  isEmbeddedReferenceUri,
  stripEmbeddedReferences,
} from "@/components/chat/composer/reference-uri"
import {
  blankLineAfter,
  isComposerEmpty,
  restampExpertNames,
  restampSkillPrefixes,
} from "@/components/chat/composer/composer-commands"
import { useComposerChromeFocus } from "@/components/chat/composer/use-composer-chrome-focus"
import { COMPOSER_EDITOR_MAX_HEIGHT } from "@/components/chat/composer/composer-sizing"
import {
  COMPOSER_BLOCK_INSET,
  COMPOSER_CELL_GAP,
  COMPOSER_FRAME_PAD,
  COMPOSER_PILL_ROUND,
  COMPOSER_HOVER_PILL,
  COMPOSER_TEXT_INSET,
  COMPOSER_TEXT_LINE,
  COMPOSER_TEXT_OPEN,
  ComposerFrame,
  composerOpenShape,
  useTextWrapped,
} from "@/components/chat/composer/composer-frame"
import {
  buildKnownInvocations,
  commandToReference,
  diskSkillTrigger,
  skillMarkedCommands,
  skillsForMenu,
  skillToReference,
} from "@/components/chat/composer/invocation-reference"
import { CommandOptionLabel } from "@/components/chat/composer/command-option-label"
import { cutSelectionToClipboard } from "@/components/chat/composer/clipboard-actions"
import {
  ComposerTokenAction,
  composerTokenOpenTarget,
} from "@/components/chat/composer/composer-token-action"
import { selectTokenForContextMenu } from "@/components/chat/composer/token-selection"
import type { TextToken } from "@/lib/text-token-at"
import { sessionToSuggestion } from "@/components/chat/composer/suggestion/adapters"
import { editorHasReference } from "@/components/chat/composer/attachment-files"
import type { ReferenceAttrs } from "@/components/chat/composer/types"
import type { Editor, JSONContent } from "@tiptap/core"
import { useReferenceSearch } from "@/components/chat/composer/use-reference-search"
import { useComposerMentionLabels } from "@/components/chat/composer/use-composer-mention-labels"
import { ComposerAddMenu } from "@/components/chat/composer/composer-add-menu"
import { ExtensionAttachmentSourceItems } from "@/components/extensions/mounts/attachment-sources"
import { ExtensionComposerActions } from "@/components/extensions/mounts/composer-actions"
import {
  ExtensionSlashCommandRows,
  slashMenuEntryAt,
  useExtensionSlashCommandRows,
  type ExtensionSlashCommandRow,
} from "@/components/extensions/mounts/slash-commands"
import type {
  AttachmentResolveResult,
  SlashCommandResult,
} from "@/lib/extensions/types.gen"
import { ComposerImageThumbnails } from "@/components/chat/composer/composer-image-thumbnails"
import { useComposerAttachments } from "@/components/chat/composer/use-composer-attachments"
import { useComposerShortcuts } from "@/components/chat/composer/use-composer-shortcuts"
import { addToDraft } from "@/components/chat/composer/add-to-draft"
import { VoiceBar, VoiceButton } from "@/components/chat/composer/voice"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { isAskPanelElement } from "@/lib/ask-panel-focus"
import { isUnderWay } from "@/lib/voice/session"
import { useVoiceShortcut } from "@/lib/voice/shortcut"
import { useComposerVoice } from "@/lib/voice/use-composer-voice"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabStore } from "@/stores/tab-store"

/**
 * Payload pushed into the composer from outside (e.g. a quoted transcript
 * selection, or the selection bubble's "ask about this" text).
 */
export type ComposerInjectContent =
  | {
      text: string
      /**
       * How `text` lands in the composer.
       *
       * - `"replace"` (default) swaps the whole document.
       * - `"append"` keeps whatever the user has already drafted and adds
       *   `text` as a trailing block, caret after it. Used for quoting a
       *   message selection, which is only ever the *start* of what the user
       *   is about to write.
       */
      mode?: "replace" | "append"
    }
  | {
      /**
       * A message this composer already let go of — a send the backend turned
       * away after the composer had cleared itself for it — as the blocks it
       * was sent as. It comes back whole, badges and images included, and
       * AFTER whatever the composer holds by then: usually nothing, but what
       * the user has started writing since is never replaced.
       */
      handBack: PromptInputBlock[]
    }

interface MessageInputProps {
  /** Answers `false` when the message was not taken: the box and the saved
   *  draft keep it then. Any other answer clears both. */
  onSend: (draft: PromptDraft, modeId?: string | null) => unknown
  placeholder?: string
  defaultPath?: string
  disabled?: boolean
  autoFocus?: boolean
  onFocus?: () => void
  className?: string
  isPrompting?: boolean
  /** A prompt sent from here is still being admitted (extension hooks run
   *  before the turn starts): the stop button stands in for send, and stops
   *  it before it goes out. */
  isAdmitting?: boolean
  onCancel?: () => void
  modes?: SessionModeInfo[]
  configOptions?: SessionConfigOptionInfo[]
  modeLoading?: boolean
  configOptionsLoading?: boolean
  selectedModeId?: string | null
  onModeChange?: (modeId: string) => void
  onConfigOptionChange?: (configId: string, valueId: string) => void
  agentType?: AgentType | null
  /** The agents to switch between, in the settings chip's popover (see
   *  `SessionSettingsPicker`). Keep it stable between renders. Without it the
   *  chip only edits the settings of the agent there is. */
  agentPicker?: ComposerAgentPicker | null
  availableCommands?: AvailableCommandInfo[] | null
  /**
   * The prompt the agent predicts the user will send next (claude-agent-acp
   * 0.92.0). Between turns the empty composer shows it as its placeholder and
   * a bare Tab fills it in, sending nothing. Not offered while a turn runs,
   * while the composer is disabled, or while a queued message is being edited.
   */
  promptSuggestion?: string | null
  /**
   * Set while there is nothing to run a message on. Pressing send then leaves
   * the message where it is and asks for that instead: `send` sends whatever
   * the composer holds by the time it is called.
   */
  onSendHeld?: (send: () => void) => void
  /**
   * Set while the agent is still to say what it takes besides text. Pressing
   * send on a message with more than that (mentions of files are text) leaves
   * it where it is, too: `send` is called once that is known.
   */
  onAttachmentsHeld?: (send: () => void) => void
  /**
   * The agent's command list is still on its way (the connection is being
   * established). The editor stays typable throughout, so `/` opens its panel
   * on a loading row instead of silently doing nothing, and fills in the moment
   * `availableCommands` lands.
   */
  commandsLoading?: boolean
  promptCapabilities: PromptCapabilitiesInfo
  attachmentTabId?: string | null
  /** Identity + switching for a composer that isn't in a tab (a canvas card).
   *  Passed straight to the folder picker below the composer; without it that
   *  picker falls back to the workspace's active tab. */
  folderPickerOverride?: ConversationFolderPickerOverride
  draftStorageKey?: string | null
  isActive?: boolean
  /** Paint the flowing active-session gradient on the composer border. Set only
   *  for the active tab while tiled across multiple sessions; a lone or
   *  non-tiled session keeps the plain default border. Independent of
   *  `isActive` (which still drives auto-focus/connect). */
  showActiveFlow?: boolean
  /** Queue the draft. `opts.promptHandle`: the draft is the approved display
   *  copy of a prompt the backend holds (a steer an extension admitted and
   *  the turn's end rerouted; plan §7.3), and the row sends that handle. */
  onEnqueue?: (
    draft: PromptDraft,
    modeId: string | null,
    opts?: { promptHandle?: PromptHandle | null }
  ) => void
  /** Id of the queue item being edited — the stable key for (re)hydration, so
   *  switching between two items with identical display text still reloads. */
  editingItemId?: string | null
  editingDraftText?: string | null
  /**
   * The queued message's full `draft.blocks`, when editing a queue item. Lets
   * the composer restore inline reference badges + attachments (not just text);
   * falls back to {@link editingDraftText} when absent.
   */
  editingDraftBlocks?: PromptInputBlock[] | null
  isEditingQueueItem?: boolean
  onSaveQueueEdit?: (draft: PromptDraft) => void
  onCancelQueueEdit?: () => void
  /** Send the draft into the RUNNING turn over the session's live-feedback
   *  channel (see {@link steerChannel}). Present only on sessions with a
   *  working delivery channel — when absent, the prompting branch renders its
   *  historical Stop-only form. `text` is the recorded/display form; `blocks`
   *  carries the full draft whenever it holds more than plain text (image
   *  attachments, file badges), encoded exactly like a normal send. Awaited:
   *  resolve = recorded (clear the draft); reject = failure, where a turn-end
   *  `NoActiveTurn` race falls back to the queue and anything else keeps the
   *  draft. */
  onSteer?: (text: string, blocks?: PromptInputBlock[]) => Promise<void>
  /** Which channel {@link onSteer} rides (`useSessionFeedback().channel`).
   *  Picks the honest copy for the mid-turn action: `native` = inserted into
   *  the turn immediately, `pull` = recorded as a note the agent reads on its
   *  next `check_user_feedback` call. Defaults to `pull` — the weaker promise
   *  — so a caller that wires `onSteer` and forgets this understates delivery
   *  rather than claiming an insert that never happened (same reason
   *  `FeedbackDialog.channel` defaults to `pull`). */
  steerChannel?: "native" | "pull"
  /** Open the live-feedback dialog (from the "+" menu). When omitted the entry
   *  is hidden (feature off). */
  onAddFeedback?: () => void
  /** Grey out the live-feedback "+" entry when a note can't be sent right now
   *  (no active turn / agent lacks the tool). */
  feedbackAddDisabled?: boolean
  /**
   * The current session's user prompts, oldest first — the ArrowUp/ArrowDown
   * recall history. A GETTER rather than an array on purpose: prompts are
   * append-only and the runtime store updates on every streaming token, so a
   * reactive prop would recompute (and re-render the composer) per token for a
   * list that is only read when the user presses Up/Down. Absent for a surface
   * with no session, or a brand-new one — which then simply has no history.
   */
  getSentHistory?: () => string[]
  injectContent?: ComposerInjectContent | null
  onInjectConsumed?: () => void
  /**
   * The conversation this composer writes to (its database id; `null` for a
   * conversation without a row yet). Set only by the conversation view: it
   * makes the composer take the drafts extensions ask for
   * (`requestComposerDraft`, plan deltas D51) — those for this conversation,
   * and those for the active one while `isActive`. Left unset, it takes none.
   */
  conversationId?: number | null
}

// Non-image files attach as inline file badges in the editor (like `@`-file
// references), not as out-of-band chips. A file with a real `file://` path uses
// that uri directly (it serializes to a ResourceLink and round-trips through the
// draft doc untouched). A path-less file (a local-desktop paste/drop carrying
// inline bytes — an embedded resource or a `data:` link) can't live in the doc,
// so its badge carries an inert `codeg://embedded/…` display uri
// (`buildEmbeddedReferenceUri`) while the real bytes-bearing block is held in the
// `embeddedPayloadsRef` map keyed by that uri. `docToPromptBlocks` drops the
// embedded badge from the prose; `buildDraft` appends the mapped block for every
// embedded badge still in the document. The `codeg://` scheme is never a real
// path (no collision with a genuine attachment) and survives the transcript's
// sanitize/harden pipeline, so it renders as an inert file badge, not a blocked
// link — see {@link buildEmbeddedReferenceUri} / {@link isEmbeddedReferenceUri}.

/** What every agent takes. */
const PLAIN_BLOCKS: PromptInputBlock["type"][] = ["text", "resource_link"]

/** In the box a finger's long press is always the system's
 *  (`useTouchMenuGuard`). */
const always = () => true

/** The notice for a send held while the agent is still responding (see
 *  `handleSend`), under one id: pressing Enter into the hold again updates the
 *  toast on screen instead of stacking another copy of it. */
const HELD_WHILE_RESPONDING_TOAST = "composer-held-while-responding"

/** The box's two shapes (see `ComposerFrame`). One line: "+", the
 *  extensions' buttons, the editor, the settings chip — as wide as the
 *  values it shows, which leave the editor its room (`textRef`) — the
 *  microphone and send. Open: the image strip (when there is one), the
 *  editor, then "+", the extensions' buttons, the settings chip (taking what
 *  room is left), the microphone and send. The extensions' buttons are in the
 *  same place in both, so they are on hand in either. Dictating, always open:
 *  the recording's bar in the place of the buttons, all but send. */
const SHAPE_LINE = {
  areas: '"plus ext editor capsule mic send"',
  columns: "auto auto minmax(0,1fr) auto auto auto",
}
/** The same while the chip has no values to fit to the room (they are still
 *  loading, or it reads the agent's name): its column is capped instead, at
 *  what the "+", the microphone, send, their gaps (8rem) and the editor's
 *  4.75rem leave. */
const SHAPE_LINE_NO_VALUES = {
  ...SHAPE_LINE,
  columns:
    "auto auto minmax(0,1fr) fit-content(calc(100% - 12.75rem)) auto auto",
}
const OPEN_COLUMNS = "auto auto minmax(0,1fr) auto auto"
const OPEN_BUTTONS = "plus ext capsule mic send"
const VOICE_BUTTONS = "voice voice voice voice send"

/** Whether a new conversation's tab, or a conversation, is still there to be
 *  opened with its draft. */
function draftHasHome(
  conversationId: number | null,
  tabId: string | null
): boolean {
  const { rawTabs } = useTabStore.getState()
  if (conversationId === null) {
    return rawTabs.some((tab) => tab.id === tabId && tab.conversationId == null)
  }
  return (
    rawTabs.some((tab) => tab.conversationId === conversationId) ||
    useAppWorkspaceStore
      .getState()
      .conversations.some((row) => row.id === conversationId)
  )
}

/** The "Space to use" pill after a suggested reply. */
const SUGGESTION_PILL =
  "rounded-4xl border border-muted-foreground/40 px-2 text-xs leading-[1.125rem] whitespace-nowrap"

/**
 * The predicted follow-up prompt over the empty editor, in the placeholder's
 * place and colour, with what takes it — a Space (or a Tab) — in a pill right
 * after it. In the editor's cell, over the editor (never in the way of a
 * click: the editor under it takes the focus), on its lines: on the one line
 * (`COMPOSER_TEXT_LINE`'s 2rem) in one line, and if it does not fit there —
 * too wide, or more than one line of its own — it says so (`onOverflow`, read
 * on the one line and as its width changes), for the box to open; open
 * (`COMPOSER_TEXT_OPEN`), wrapped over as many 1.375rem lines as it takes, the
 * pill at its end, the cell as tall as they are. Open, a change of its width
 * (the box resized) asks for it to be measured on the one line again
 * (`onRefit`): it may fit there now.
 */
function SuggestionHint({
  suggestion,
  hint,
  open,
  onOverflow,
  onRefit,
}: {
  suggestion: string
  hint: string
  open: boolean
  onOverflow: () => void
  onRefit: () => void
}) {
  const textRef = useRef<HTMLSpanElement>(null)
  const boxRef = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    if (open) return
    const text = textRef.current
    if (!text) return
    // A line break of its own: never one line (the one line would run its
    // lines together).
    if (suggestion.includes("\n")) {
      onOverflow()
      return
    }
    // Layout px on both sides, so a zoomed canvas reads the same.
    const read = () => {
      if (text.scrollWidth > text.clientWidth + 1) onOverflow()
    }
    read()
    if (typeof ResizeObserver === "undefined") return
    const ro = new ResizeObserver(read)
    ro.observe(text)
    return () => ro.disconnect()
  }, [open, suggestion, onOverflow])
  useLayoutEffect(() => {
    if (!open) return
    const box = boxRef.current
    if (!box || typeof ResizeObserver === "undefined") return
    let width: number | null = null
    const ro = new ResizeObserver(() => {
      const now = box.offsetWidth
      if (width !== null && now !== width) onRefit()
      width = now
    })
    ro.observe(box)
    return () => ro.disconnect()
  }, [open, onRefit])

  const tone =
    "pointer-events-none z-10 text-base text-muted-foreground md:text-sm"
  if (!open) {
    return (
      <div
        aria-hidden
        data-prompt-suggestion=""
        className={cn(tone, "flex h-8 min-w-0 items-center gap-2")}
      >
        <span ref={textRef} className="min-w-0 truncate">
          {suggestion}
        </span>
        <span className={cn(SUGGESTION_PILL, "shrink-0")}>{hint}</span>
      </div>
    )
  }
  return (
    <div
      ref={boxRef}
      aria-hidden
      data-prompt-suggestion=""
      // Inset as the open text is (`COMPOSER_TEXT_OPEN`).
      className={cn(
        tone,
        COMPOSER_TEXT_INSET,
        "min-w-0 pe-1 leading-[1.375rem] break-words whitespace-pre-wrap"
      )}
    >
      {suggestion}
      <span
        className={cn(SUGGESTION_PILL, "ms-2 inline-block align-[0.0625rem]")}
      >
        {hint}
      </span>
    </div>
  )
}

function SelectorLoadingChip({ label }: { label: string }) {
  return (
    <div className="flex items-center gap-2 px-3 py-2 text-sm text-muted-foreground">
      <span className="h-1.5 w-1.5 rounded-full bg-primary animate-pulse" />
      <span>{label}</span>
    </div>
  )
}

export function MessageInput({
  onSend,
  placeholder,
  defaultPath,
  disabled = false,
  autoFocus = false,
  onFocus,
  className,
  isPrompting = false,
  isAdmitting = false,
  onCancel,
  modes,
  configOptions,
  modeLoading = false,
  configOptionsLoading = false,
  selectedModeId,
  onModeChange,
  onConfigOptionChange,
  agentType,
  agentPicker = null,
  availableCommands,
  promptSuggestion,
  onSendHeld,
  onAttachmentsHeld,
  commandsLoading = false,
  promptCapabilities,
  attachmentTabId,
  folderPickerOverride,
  draftStorageKey,
  isActive = false,
  showActiveFlow = false,
  onEnqueue,
  editingItemId,
  editingDraftText,
  editingDraftBlocks,
  isEditingQueueItem = false,
  onSaveQueueEdit,
  onCancelQueueEdit,
  onSteer,
  steerChannel = "pull",
  onAddFeedback,
  feedbackAddDisabled,
  injectContent,
  onInjectConsumed,
  conversationId,
  getSentHistory,
}: MessageInputProps) {
  const t = useTranslations("Folder.chat.messageInput")
  const tExt = useTranslations("extensions.X3")
  const tNote = useTranslations("LiveFeedback")
  const tQueue = useTranslations("Folder.chat.messageQueue")
  // Kept as a separate binding from `t` so its call sites — exclusively
  // upload / attachment toasts — read as a single coherent group when
  // scanning the file. Same namespace, no extra runtime cost.
  const tAttach = useTranslations("Folder.chat.messageInput")
  const tVoice = useTranslations("Voice")
  // Skills read from disk feed the menu only for an agent that does not
  // advertise them itself: Codex under `$` (its native command set is very
  // small), Antigravity and OpenCode under `/` beside their commands (their
  // ACP servers list only commands, never a skill), and custom agents under `/`
  // from the skill directories their user declared (codeg cannot know what an
  // arbitrary ACP server advertises). Every other built-in agent surfaces its
  // skills through ACP `availableCommands`, so a disk scan would only repeat
  // them — skip it.
  const skillTrigger = diskSkillTrigger(agentType)
  // Pass the working dir so we see both global skills and folder-scoped
  // project skills (e.g. `{folder}/.codex/skills`). Without this, users
  // only ever saw global skills in the `$` autocomplete.
  const availableSkills = useAgentSkills(
    skillTrigger ? (agentType ?? null) : null,
    defaultPath ?? null
  )
  const skillPrefix = agentType === "codex" ? "$" : "/"
  // Exactly what the `/`·`$` menu below can offer. Seeding or pasting text turns
  // a bare `/cmd`·`$skill` token into a badge only when it is on this list, so
  // prose the agent has no command for stays prose.
  const knownInvocations = useMemo(
    () =>
      buildKnownInvocations(availableCommands, availableSkills, skillPrefix),
    [availableCommands, availableSkills, skillPrefix]
  )
  // The hydration effects below read the list through this ref inside their
  // deferred frame, never from their dependency array. `buildKnownInvocations`
  // mints a fresh Set whenever the agent re-advertises (and on every render for
  // a host that passes `availableCommands={conn.availableCommands ?? []}`), and
  // those effects claim a one-shot guard synchronously but do the restore in a
  // rAF whose cleanup cancels it: a new identity landing in that gap would
  // cancel the frame and then bail on the already-claimed guard, dropping the
  // draft entirely. Reading it late is also the more accurate answer — it is
  // whatever the agent advertises at the moment the content is actually seeded.
  const knownInvocationsRef = useRef(knownInvocations)
  useEffect(() => {
    knownInvocationsRef.current = knownInvocations
  }, [knownInvocations])
  const { shortcuts } = useShortcutSettings()
  const effectiveDraftStorageKey = draftStorageKey ?? null
  // The link to the server is down: a draft can still be written, nothing
  // can be sent (nor queued: a queued message would go out by itself later).
  const linkDown = useWebLinkDown()
  const resolvedPlaceholder = linkDown
    ? t("writeWhileOffline")
    : (placeholder ?? t("askAnything"))
  // The predicted follow-up prompt, only where sending it could follow: never
  // mid-turn (Enter then queues or steers), never into a queued message being
  // edited, never into a composer that cannot send.
  const offeredSuggestion =
    !isPrompting && !disabled && !linkDown && !isEditingQueueItem
      ? promptSuggestion?.trim() || null
      : null
  // A suggestion takes the placeholder's place, drawn with its "Space to
  // use" hint over the empty editor (`SuggestionHint`).
  const shownPlaceholder = offeredSuggestion ? "" : resolvedPlaceholder
  const editorRef = useRef<RichComposerHandle>(null)
  // Prompt-history navigation. `historyRef` is seeded from `getSentHistory`
  // lazily, the first time the user steps into history, so a session that never
  // uses it pays nothing.
  const historyRef = useRef<string[]>([])
  const historyIndexRef = useRef<number | null>(null)
  const historyDraftRef = useRef<{
    json: JSONContent | null
    text: string
  } | null>(null)
  // True while the history itself writes the document, so the resulting
  // onChange is not mistaken for a user edit that ends navigation.
  const applyingHistoryRef = useRef(false)
  // A conversation switch ends navigation: the recalled entries and the stashed
  // draft belong to the session that was on screen. The next Up re-seeds from
  // the new session's own prompts.
  useEffect(() => {
    historyIndexRef.current = null
    historyDraftRef.current = null
    historyRef.current = []
  }, [effectiveDraftStorageKey])
  const containerRef = useRef<HTMLDivElement>(null)
  // The editor owns the content now; this mirror of its empty state drives the
  // send button and `hasSendableContent`.
  const [composerEmpty, setComposerEmpty] = useState(true)
  // Flips true once the RichComposer's async (immediatelyRender:false) editor has
  // mounted, so the hydration effect can use the imperative handle.
  const [composerReady, setComposerReady] = useState(false)

  const syncComposerEmpty = useCallback(() => {
    const ed = editorRef.current?.getEditor()
    setComposerEmpty(ed ? isComposerEmpty(ed) : true)
  }, [])

  // What this composer holds that its saved draft may not show yet — typing
  // inside the save debounce, image attachments (never saved), a file still
  // being read or uploaded — reported per draft key for the tab store, which
  // reads it before tidying a "blank" draft tab away. An intake is reported
  // the moment it starts; the rest once React has committed it (below).
  const composerId = useId()
  const reportIntakeStart = useCallback(() => {
    if (!effectiveDraftStorageKey) return
    setLiveComposerContent(
      effectiveDraftStorageKey,
      `${composerId}:intake`,
      true
    )
  }, [composerId, effectiveDraftStorageKey])

  // ── Voice input ──
  // The draft a dictation belongs to. Not `effectiveDraftStorageKey` itself:
  // a new conversation's first message gives it another key with this box, and
  // what is in it, still the same — a change of owner would end the recording.
  // So it follows once nothing is being dictated.
  const [voiceDraftKey, setVoiceDraftKey] = useState(effectiveDraftStorageKey)
  const voiceOwner = voiceDraftKey ?? composerId
  // Where the draft is by the time a text comes with this box gone.
  const draftHomeRef = useRef({
    draftKey: effectiveDraftStorageKey,
    conversationId,
    tabId: attachmentTabId ?? null,
    isEditingQueueItem,
  })
  useLayoutEffect(() => {
    draftHomeRef.current = {
      draftKey: effectiveDraftStorageKey,
      conversationId,
      tabId: attachmentTabId ?? null,
      isEditingQueueItem,
    }
  })
  const saveVoiceToDraft = useCallback((text: string): boolean => {
    const home = draftHomeRef.current
    // Only the conversation view's draft is sure to be opened again.
    if (!home.draftKey || home.conversationId === undefined) return false
    // The box went on to a queued message: it does not read its draft again
    // after that, and writes over it with the next thing typed.
    if (home.isEditingQueueItem) return false
    if (!draftHasHome(home.conversationId, home.tabId)) return false
    addToDraft(home.draftKey, text)
    return true
  }, [])
  const projectName = useAppWorkspaceStore((state) => {
    const folder = state.allFolders.find((entry) => entry.path === defaultPath)
    if (!folder || folder.kind === "chat") return null
    // A worktree's own name is its branch's.
    const root = state.allFolders.find((entry) => entry.id === folder.parent_id)
    return (root ?? folder).name
  })
  // Hidden behind another tab or page. Not `isActive`: that is one of the
  // conversations shown side by side, and the others are there to be spoken
  // to as well.
  const hostHidden = useOverlayHostHidden()
  // Never `disabled`: as typing, dictating goes on while the agent connects.
  const voice = useComposerVoice({
    editorRef,
    ownerKey: isEditingQueueItem
      ? `${voiceOwner}#queued:${editingItemId ?? ""}`
      : voiceOwner,
    // A queued message being edited is not the draft: its text is offered to
    // copy instead.
    saveToDraft: isEditingQueueItem ? undefined : saveVoiceToDraft,
    hints: projectName ? [projectName] : undefined,
    folderPath: defaultPath,
    active: !hostHidden,
  })
  if (voice.phase === "idle" && voiceDraftKey !== effectiveDraftStorageKey) {
    setVoiceDraftKey(effectiveDraftStorageKey)
  }
  useVoiceShortcut(voice, containerRef)
  const { interceptSend, dropSend, prewarm: prewarmVoice, sendPending } = voice
  // Another folder or agent picked while a send waits: it was not meant for
  // that one.
  useLayoutEffect(() => dropSend(), [dropSend, defaultPath, agentType])
  const voiceUp = voice.phase !== "idle"
  // Its text is still to come: it counts as content.
  const dictating = isUnderWay(voice.phase)
  // Nothing is added to a message whose send waits for its text.
  const locked = disabled || sendPending
  // Read-only, the editor lets go of the focus. It takes it back after if it
  // had it at the press (on a phone, dictated to with the keyboard down, it
  // did not) and the person did not go elsewhere.
  const refocusRef = useRef(false)
  useLayoutEffect(() => {
    if (sendPending) {
      const dom = editorRef.current?.getEditor()?.view.dom
      refocusRef.current = dom?.contains(document.activeElement) === true
      return
    }
    if (!refocusRef.current) return
    refocusRef.current = false
    // Editable again only after this commit's effects.
    const raf = requestAnimationFrame(() => {
      const at = document.activeElement
      if (
        at === null ||
        at === document.body ||
        containerRef.current?.contains(at)
      ) {
        editorRef.current?.getEditor()?.view.focus()
      }
    })
    return () => cancelAnimationFrame(raf)
  }, [sendPending])
  const handleEditorFocus = useCallback(() => {
    // No pointer comes near the microphone first.
    if (isPrimaryPointerCoarse()) prewarmVoice()
    onFocus?.()
  }, [onFocus, prewarmVoice])

  // Attachments (images → thumbnail strip, files → inline badges) and the "+"
  // menu's insertable shortcuts. Both are shared with the to-do task composers,
  // so paste/drop/pick and the skill/quick-message entries behave identically
  // wherever a prompt is written.
  const attach = useComposerAttachments({
    editorRef,
    containerRef,
    disabled: locked,
    promptCapabilities,
    attachmentTabId,
    defaultPath,
    logLabel: "MessageInput",
    onIntakeStart: reportIntakeStart,
  })
  const {
    attachments,
    embeddedPayloadsRef,
    clearAttachments,
    hasUploadingImage,
    hydrateFromBlocks,
    imagePromptBlocks,
    imagesToFiles,
    appendTextSnapshotAttachment,
  } = attach

  // Extension mount points' edits to the draft (plan §8.5). Their answers
  // come late (a slash command's result, an attachment source's snapshot
  // after the "+" menu closed), so each request captures this composer's
  // context: a generation that moves on whenever the conversation, the
  // workspace folder or the active tab changes, and when the composer
  // unmounts. An answer for a generation that has passed is dropped (plan
  // §8.5: switching workspace or conversation drops late results). A
  // button's text goes in at the caret. Nothing is sent.
  // Moved on at commit (layout effects), so no answer slips in between a
  // context change and passive effects running.
  const extensionContextGenerationRef = useRef(0)
  useLayoutEffect(() => {
    extensionContextGenerationRef.current += 1
  }, [conversationId, defaultPath, isActive])
  useLayoutEffect(
    () => () => {
      extensionContextGenerationRef.current += 1
    },
    []
  )
  const captureExtensionContext = useCallback(() => {
    const generation = extensionContextGenerationRef.current
    return () => extensionContextGenerationRef.current === generation
  }, [])
  const handleExtensionAttach = useCallback(
    (attachment: AttachmentResolveResult) => {
      dropSend()
      appendTextSnapshotAttachment(attachment)
      const editor = editorRef.current?.getEditor()
      if (editor) setComposerEmpty(isComposerEmpty(editor))
    },
    [appendTextSnapshotAttachment, dropSend]
  )
  const handleExtensionInsertText = useCallback(
    (text: string) => {
      const handle = editorRef.current
      const editor = handle?.getEditor()
      if (!handle || !editor) return
      dropSend()
      handle.insertTextAtCursor(text)
      setComposerEmpty(isComposerEmpty(editor))
    },
    [dropSend]
  )
  const menuShortcuts = useComposerShortcuts({
    editorRef,
    agentType: agentType ?? null,
    onAfterInsert: syncComposerEmpty,
    logLabel: "MessageInput",
  })

  // Whether the async Clipboard read API is usable here. It's absent in
  // non-secure web deployments served over HTTP/LAN (see installClipboardFallback
  // in lib/utils, which only shims writeText), so the composer's custom
  // right-click "Paste" can't work there. When false we keep the radix context
  // menu disabled and let the browser's native menu through — its Paste still
  // works over the editable text. Resolved on the client after mount so SSR and
  // the first client render agree (no hydration mismatch on the trigger).
  const [clipboardReadSupported, setClipboardReadSupported] = useState(false)
  // Snapshotted when the custom right-click menu opens: whether the editor holds
  // a non-empty selection, which gates the Cut/Copy items. Read from the editor's
  // ProseMirror state (not the DOM Selection) so it stays correct after the radix
  // menu takes focus.
  const [contextSelectionActive, setContextSelectionActive] = useState(false)
  // The token the last right click landed on, selected before the menu opened
  // so every item below acts on it. Null when the pointer found nothing to act
  // on (whitespace, the chrome around the text); cleared when the menu closes.
  const [contextToken, setContextToken] = useState<TextToken | null>(null)
  const isPromptingRef = useRef(isPrompting)
  const hydratedRef = useRef(false)
  // Tracks the last queue-item id hydrated, so a re-edit of the *same* item
  // doesn't clobber the user's in-progress changes — keyed on id, not display
  // text (two attachment-only items share the text "Attached 1 attachment").
  const prevEditingItemIdRef = useRef<string | null>(null)
  // Bridge so the early `onChange` handler can call the editor-driven slash
  // detection that is defined further down (after the slash state).
  const detectSlashTriggerRef = useRef<(() => void) | null>(null)

  useEffect(() => {
    isPromptingRef.current = isPrompting
  }, [isPrompting])

  useEffect(() => {
    // navigator.clipboard is undefined at runtime in non-secure contexts even
    // though the DOM types claim it is always present, so guard with typeof.
    // eslint-disable-next-line react-hooks/set-state-in-effect -- browser-only read after mount keeps static-export hydration consistent
    setClipboardReadSupported(
      typeof navigator !== "undefined" &&
        typeof navigator.clipboard?.readText === "function"
    )
  }, [])

  // Localized group headings + panel chrome for the `@` mention panel.
  const {
    groupLabels: referenceGroupLabels,
    uiLabels: mentionUiLabels,
    primaryAssistantName,
  } = useComposerMentionLabels()

  // Live data sources for the unified `@` mention panel. Pre-warmed only while
  // this composer is the active one (`enabled`). Referentially stable.
  const referenceSearch = useReferenceSearch({
    defaultPath: defaultPath ?? null,
    enabled: isActive,
    labels: referenceGroupLabels,

    primaryAssistantName,
  })

  // Debounced v2 draft persistence. We snapshot the Tiptap *document* (JSON, not
  // Markdown) ~300ms after the last change so inline reference badges survive a
  // reload — a Markdown round-trip would downgrade them to plain links.
  const draftSaveTimerRef = useRef<number | null>(null)
  /** Persist (or clear) the draft from the document as it stands right now. */
  const writeDraftNow = useCallback(() => {
    const ed = editorRef.current
    if (!ed || !effectiveDraftStorageKey) return
    if (ed.isEmpty()) {
      clearMessageInputDraftV2(effectiveDraftStorageKey)
    } else {
      saveMessageInputDraftV2(
        effectiveDraftStorageKey,
        stripEmbeddedReferences(ed.getJSON())
      )
    }
  }, [effectiveDraftStorageKey])
  const scheduleDraftSave = useCallback(() => {
    if (typeof window === "undefined") return
    if (!effectiveDraftStorageKey || isEditingQueueItem) return
    if (draftSaveTimerRef.current != null) {
      window.clearTimeout(draftSaveTimerRef.current)
    }
    draftSaveTimerRef.current = window.setTimeout(() => {
      draftSaveTimerRef.current = null
      writeDraftNow()
    }, 300)
  }, [effectiveDraftStorageKey, isEditingQueueItem, writeDraftNow])
  /**
   * Land a *pending* debounced save immediately, before something other than
   * the user replaces the document. A save scheduled by the keystrokes that
   * preceded a prompt recall would otherwise fire ~300ms later — after the
   * recall — and store the recalled prompt in place of the draft it replaced.
   */
  const flushDraftSave = useCallback(() => {
    if (typeof window === "undefined") return
    if (draftSaveTimerRef.current == null) return
    window.clearTimeout(draftSaveTimerRef.current)
    draftSaveTimerRef.current = null
    writeDraftNow()
  }, [writeDraftNow])

  // Switching questions can replace an editor before the debounce expires.
  // Flush while the old editor is still attached, also when a new question
  // gets its permanent storage key.
  useLayoutEffect(() => {
    if (isAskPanelElement(containerRef.current)) return flushDraftSave
  }, [flushDraftSave])

  useEffect(() => {
    return () => {
      if (draftSaveTimerRef.current != null && typeof window !== "undefined") {
        window.clearTimeout(draftSaveTimerRef.current)
      }
    }
  }, [])

  // One-time hydration once the editor is ready: a queue-edit payload, else a v2
  // draft document (or a legacy v1 Markdown draft migrated forward). Guarded so
  // it never re-runs and clobbers later user edits.
  useEffect(() => {
    if (!composerReady || hydratedRef.current) return
    hydratedRef.current = true
    if (!editorRef.current) return
    // Bookkeeping stays synchronous so the sibling re-hydrate effect below sees
    // the claimed item and doesn't double-hydrate; only the editor mutation is
    // deferred to the next frame. Restoring a draft/queue payload that contains
    // a reference badge inserts a React NodeView, which @tiptap/react renders
    // with a synchronous flushSync() — running that here in the effect body
    // trips React's "flushSync from inside a lifecycle method" warning.
    if (
      isEditingQueueItem &&
      (editingDraftBlocks != null || editingDraftText != null)
    ) {
      prevEditingItemIdRef.current = editingItemId ?? null
    }
    const raf = requestAnimationFrame(() => {
      const ed = editorRef.current
      if (!ed) return
      if (
        isEditingQueueItem &&
        (editingDraftBlocks != null || editingDraftText != null)
      ) {
        const editor = ed.getEditor()
        if (editingDraftBlocks && editingDraftBlocks.length > 0 && editor) {
          // Full fidelity: restore inline badges + images from the blocks.
          hydrateFromBlocks(
            editor,
            editingDraftBlocks,
            knownInvocationsRef.current
          )
        } else if (editingDraftText != null) {
          ed.setText(editingDraftText)
        }
      } else if (effectiveDraftStorageKey) {
        const loaded = loadMessageInputDraftV2(effectiveDraftStorageKey)
        if (loaded?.kind === "doc") {
          ed.setDoc(loaded.doc)
        } else if (loaded?.kind === "legacyMarkdown") {
          ed.setText(loaded.markdown)
        }
      }
      const editor = ed.getEditor()
      setComposerEmpty(editor ? isComposerEmpty(editor) : true)
    })
    return () => cancelAnimationFrame(raf)
  }, [
    composerReady,
    isEditingQueueItem,
    editingItemId,
    editingDraftText,
    editingDraftBlocks,
    effectiveDraftStorageKey,
    hydrateFromBlocks,
  ])

  // Focus the composer the moment the editor exists and this tab is active, so
  // the caret lands as soon as the chat opens — without waiting for the ACP
  // connection to come up. The editor is always editable (RichComposer receives
  // no `disabled`; sends are gated in `handleSend`, not editability), so the old
  // `!disabled` gate only postponed the caret until "connected" for no real
  // reason. Deliberately NOT keyed on `disabled`: once focus lands on open, a
  // later connect (disabled → false) must never re-run this and yank focus back.
  // Keyed on `composerReady` because `immediatelyRender: false` builds the
  // editor a tick after mount (mirrors the hydration effect's gate). Ordered
  // after that hydration effect so this rAF runs after its setContent, landing
  // the caret at the end of a restored draft rather than before it.
  //
  // Skipped on a coarse pointer, where focusing the editor raises the soft
  // keyboard over the transcript. Each trigger here is a moment the user is
  // more likely reading than typing: a session opening, a switch to one, a turn
  // ending. Tapping the composer still focuses it (natively in the text, the
  // chrome-press handler in the padding), so the keyboard comes up on demand.
  // The pointer kind is read when the focus would happen, not subscribed to.
  // Every open tab keeps its composer mounted, so a subscription would cost
  // each one a listener and a re-render on every pointer change. As a
  // dependency here it would also focus an idle composer when the pointer turns
  // fine (a 2-in-1 docking to its mouse).
  useEffect(() => {
    if (!isActive || !composerReady || isPrompting) return
    if (isPrimaryPointerCoarse()) return
    const raf = requestAnimationFrame(() => {
      // The source and its docked question can both be active. A reply
      // finishing on one side must not divert keystrokes from the other.
      const focused = document.activeElement
      if (
        focused?.matches('input, textarea, [contenteditable="true"]') &&
        isAskPanelElement(focused) !== isAskPanelElement(containerRef.current)
      )
        return
      // A turn that ends doesn't take the caret out of this tile's find bar.
      const finding = focused
        ?.closest("[data-conversation-find]")
        ?.closest("[data-tile-scroll-item]")
      if (finding?.contains(containerRef.current)) return
      editorRef.current?.focus()
    })
    // Dropped if the tab goes inactive or a turn starts before the frame runs.
    // A tiled group keeps that composer on screen, where it would take the caret.
    return () => cancelAnimationFrame(raf)
  }, [isActive, composerReady, isPrompting])

  // Re-hydrate when the user (re)edits a *different* queue item after the
  // initial mount hydration above. Keyed on the item id (not display text) so
  // switching between two items with identical text still reloads.
  useEffect(() => {
    if (
      isEditingQueueItem &&
      editingItemId != null &&
      editingItemId !== prevEditingItemIdRef.current
    ) {
      prevEditingItemIdRef.current = editingItemId
      // Same flushSync deferral as the hydration effect above: hydrateFromBlocks
      // can insert reference-badge NodeViews (synchronous @tiptap/react
      // flushSync). Mutation + focus run next frame, off the commit phase.
      const raf = requestAnimationFrame(() => {
        const editor = editorRef.current?.getEditor()
        if (editingDraftBlocks && editingDraftBlocks.length > 0 && editor) {
          hydrateFromBlocks(
            editor,
            editingDraftBlocks,
            knownInvocationsRef.current
          )
        } else if (editingDraftText != null) {
          editorRef.current?.setText(editingDraftText)
        }
        setComposerEmpty(editor ? isComposerEmpty(editor) : true)
        editorRef.current?.focus()
      })
      return () => cancelAnimationFrame(raf)
    } else if (!isEditingQueueItem) {
      prevEditingItemIdRef.current = null
    }
  }, [
    isEditingQueueItem,
    editingItemId,
    editingDraftText,
    editingDraftBlocks,
    hydrateFromBlocks,
  ])

  useEffect(() => {
    if (!injectContent || !composerReady) return
    const payload = injectContent
    // Defer the editor mutation to the next frame. Hydrating a handed-back
    // message's badges creates React NodeViews, which @tiptap/react renders
    // with a synchronous flushSync(); doing that here in the effect body runs
    // flushSync during
    // React's commit phase and trips the "flushSync was called from inside a
    // lifecycle method" warning. Scheduling it out of the commit phase is the
    // same rAF pattern the hydration effects above use. onInjectConsumed fires
    // inside the frame so the synchronous body never flips injectContent → null
    // and lets the cleanup cancel our own rAF before it runs.
    const raf = requestAnimationFrame(() => {
      const handle = editorRef.current
      dropSend()
      if ("handBack" in payload) {
        // Added after whatever the composer holds, never in its place. The
        // restore's edits reach `handleComposerChange` like typing does, so
        // the stored draft the send cleared is written again too.
        const editor = handle?.getEditor()
        if (editor) {
          hydrateFromBlocks(
            editor,
            payload.handBack,
            knownInvocationsRef.current,
            { append: true }
          )
          setComposerEmpty(isComposerEmpty(editor))
        }
      } else if (handle) {
        if (payload.mode === "append") {
          // Land at the end of whatever is already drafted, separated by a blank
          // line so a Markdown block (the quote) is never glued onto the tail of
          // the user's own sentence. `focus()` places the caret at end-of-doc
          // first: the user was interacting with the transcript, so the editor's
          // remembered selection is stale and could be anywhere.
          const editor = handle.getEditor()
          const existing = editor ? serializeDocToText(editor.state.doc) : ""
          handle.focus()
          handle.insertTextAtCursor(
            `${blankLineAfter(existing)}${payload.text}\n\n`
          )
        } else {
          handle.setText(payload.text)
          handle.focus()
        }
        setComposerEmpty(false)
      }
      onInjectConsumed?.()
    })
    return () => cancelAnimationFrame(raf)
  }, [
    injectContent,
    composerReady,
    onInjectConsumed,
    hydrateFromBlocks,
    dropSend,
  ])

  // Drafts extensions ask for (`requestComposerDraft`, plan deltas D51): only
  // filled in, never sent. An empty composer takes the text as its draft; one
  // holding the user's own words keeps them and gets the text after a blank
  // line, so a request never throws away what the user wrote.
  useEffect(() => {
    if (conversationId === undefined) return
    return subscribeComposerDraft((request) => {
      const target = request.target
      const mine =
        target.kind === "active"
          ? isActive
          : conversationId !== null && target.conversationId === conversationId
      if (!mine) return false
      const handle = editorRef.current
      const editor = handle?.getEditor()
      if (!handle || !editor) return false
      dropSend()
      if (isComposerEmpty(editor)) {
        handle.setText(request.text)
      } else {
        const existing = serializeDocToText(editor.state.doc)
        handle.focus()
        handle.insertTextAtCursor(`${blankLineAfter(existing)}${request.text}`)
      }
      setComposerEmpty(isComposerEmpty(editor))
      handle.focus()
      return true
    })
  }, [conversationId, isActive, dropSend])

  // A skill / expert badge freezes its invocation prefix (`$` for Codex, `/`
  // elsewhere) at insert time. On the welcome page users routinely click a
  // quick-skill card while the default agent is selected and only then switch to
  // Codex via the picker below — the badge would keep its `/` and Codex would
  // parse the leading `/skill` as a slash command and reject the turn. Re-stamp
  // the existing skill badges whenever the effective prefix changes so the
  // leading invocation always matches the selected agent (ACP slash commands
  // carry no scope and stay `/`). rAF-deferred like the sibling editor-mutation
  // effects to stay off React's commit phase — the badge NodeView re-renders via
  // a synchronous flushSync().
  // An expert's name goes with the agent too: a Harness plugin installed
  // whole gives it as `superpowers:<id>` to one agent, as `<id>` to another.
  const expertInvocation = menuShortcuts.expertInvocation
  useEffect(() => {
    if (!composerReady) return
    const raf = requestAnimationFrame(() => {
      const editor = editorRef.current?.getEditor()
      if (editor) {
        restampSkillPrefixes(editor, skillPrefix)
        restampExpertNames(editor, expertInvocation)
      }
    })
    return () => cancelAnimationFrame(raf)
  }, [skillPrefix, expertInvocation, composerReady])

  const handleComposerChange = useCallback(() => {
    // The history's own writes are not edits. They must not end navigation, and
    // they must not be saved as the draft: overwriting the stored draft with a
    // recalled prompt would lose what the user had typed if they closed the tab
    // without stepping back down. An actual edit falls into the branch below
    // and saves normally.
    if (!applyingHistoryRef.current) {
      if (historyIndexRef.current !== null) {
        historyIndexRef.current = null
        historyDraftRef.current = null
      }
      scheduleDraftSave()
    }
    syncComposerEmpty()
    detectSlashTriggerRef.current?.()
  }, [syncComposerEmpty, scheduleDraftSave])

  // Arrow-key prompt history. RichComposer only calls this from the document
  // edge, so the caret keeps moving line by line inside a multi-line entry. A
  // step lands on the edge it travelled FROM — the top for older, the bottom
  // for newer — so pressing the same key again keeps going. Editing ends the
  // navigation (see `handleComposerChange`); re-entry always starts at the
  // newest prompt. Returns true to consume the key.
  const handleHistoryKeyDown = useCallback(
    (direction: HistoryDirection): boolean => {
      // Queue-edit mode owns the composer's content: recalling a chat prompt
      // would replace the queued message being edited.
      if (isEditingQueueItem) return false
      if (direction === "older" && historyIndexRef.current === null) {
        // Fresh navigation: seed here so a prompt sent since the last one is
        // included, then stash the box before the first recall replaces it.
        historyRef.current = getSentHistory?.() ?? []
      }
      const step = stepComposerHistory(
        historyRef.current,
        historyIndexRef.current,
        direction
      )
      if (step.action === "none") {
        // Keep the key while a navigation is open; with nothing to recall, let
        // it fall through to the editor's caret movement.
        return historyIndexRef.current !== null
      }
      if (step.enters) {
        historyDraftRef.current = {
          json: editorRef.current?.getJSON() ?? null,
          text: editorRef.current?.getText() ?? "",
        }
        // A save the typing just before this keypress scheduled would fire
        // ~300ms from now, AFTER the recall, and persist the recalled prompt
        // as the draft. Land it on the document it was scheduled for instead —
        // the stash above only lives in memory, so storage is what survives a
        // tab switch made while a recalled prompt is on screen.
        flushDraftSave()
      }
      applyingHistoryRef.current = true
      if (step.action === "show") {
        editorRef.current?.setText(step.text ?? "")
      } else {
        const draft = historyDraftRef.current
        if (draft?.json) editorRef.current?.setDoc(draft.json)
        else editorRef.current?.setText(draft?.text ?? "")
        historyDraftRef.current = null
      }
      // Land on the edge we travelled from, so the SAME key keeps stepping.
      editorRef.current
        ?.getEditor()
        ?.commands.focus(direction === "older" ? "start" : "end")
      applyingHistoryRef.current = false
      historyIndexRef.current = step.index
      return true
    },
    [flushDraftSave, getSentHistory, isEditingQueueItem]
  )

  const handleComposerReady = useCallback(() => {
    setComposerReady(true)
  }, [])

  // Localised HERE, once, at the source: the settings chip, its accessible
  // name and every control in its popover all read these arrays, so one pass
  // covers them all. Non-DeepSeek agents get their arrays back unchanged,
  // identity included, so the memos below do not churn.
  const vocabulary = useAgentVocabulary(agentType)
  const availableModes = useMemo(
    () => vocabulary.modes(modes ?? []),
    [modes, vocabulary]
  )
  const availableConfigOptions = useMemo(
    () => vocabulary.configOptions(configOptions ?? []),
    [configOptions, vocabulary]
  )
  const hasConfigOptions = availableConfigOptions.length > 0
  const hasModes = availableModes.length > 0

  // `null` while none is selected: no mode stands in for the user's choice.
  const effectiveModeId =
    availableModes.find((mode) => mode.id === selectedModeId)?.id ?? null
  const showModeSelector = hasModes && !hasConfigOptions
  const settingsLoadingLabel = configOptionsLoading
    ? t("loadingSettings")
    : modeLoading
      ? t("loadingMode")
      : null
  const hasAnySelector =
    hasConfigOptions || showModeSelector || settingsLoadingLabel !== null
  const hasFolderBranchPicker = useConversationFolderBranchPickerVisible(
    attachmentTabId,
    folderPickerOverride
  )
  const folderBranchPickerAttached = hasFolderBranchPicker
  const imageAttachments = attach.imageAttachments
  const hasAttachments = attachments.length > 0
  const hasSendableContent = !composerEmpty || hasAttachments || dictating
  // The committed half of the report above: what the composer holds, and
  // whether an intake is still in flight (once it settles, what it brought is
  // already in `hasSendableContent` here). `intakeRevision` re-runs this after
  // every intake, even one that started and settled within one render batch,
  // where `intakePending` reads false both times.
  const { intakePending, intakeRevision } = attach
  useEffect(() => {
    if (!effectiveDraftStorageKey) return
    const intakeId = `${composerId}:intake`
    setLiveComposerContent(
      effectiveDraftStorageKey,
      composerId,
      hasSendableContent
    )
    setLiveComposerContent(effectiveDraftStorageKey, intakeId, intakePending)
    return () => {
      setLiveComposerContent(effectiveDraftStorageKey, composerId, false)
      setLiveComposerContent(effectiveDraftStorageKey, intakeId, false)
    }
  }, [
    composerId,
    effectiveDraftStorageKey,
    hasSendableContent,
    intakePending,
    intakeRevision,
  ])

  // ── Slash command autocomplete ──
  //
  // The slash list shows the agent's own `availableCommands` verbatim —
  // experts are advertised as commands and now appear here alongside the
  // rest. An agent that does not advertise its skills also gets the ones read
  // from disk (experts are symlinked skills, so they surface there too): Codex
  // on a `$`-triggered list, because its native command set is very small, and
  // Antigravity after its commands on `/`.
  const [slashMenuOpen, setSlashMenuOpen] = useState(false)
  const [slashSelectedIndex, setSlashSelectedIndex] = useState(0)
  // The trigger char (`/` for agent commands, `$` for Codex skills) and the
  // typed filter token, both derived from the editor caret by
  // `detectSlashTrigger` rather than from a raw string offset.
  const [slashTriggerChar, setSlashTriggerChar] = useState<"/" | "$" | null>(
    null
  )
  const [slashFilter, setSlashFilter] = useState("")
  // Where the live trigger token that opened the menu starts (document
  // position), so an extension row only ever removes that token.
  const slashTriggerFromRef = useRef<number | null>(null)
  const slashCommands = useMemo(
    () => availableCommands ?? [],
    [availableCommands]
  )
  // Read off the full list, not the filtered one, so typing never moves the
  // rows' icon column in or out.
  const skillCommandNames = useMemo(
    () => skillMarkedCommands(slashCommands),
    [slashCommands]
  )
  const filteredSlashCommands = useMemo(() => {
    if (!slashMenuOpen || slashCommands.length === 0) return []
    if (slashTriggerChar !== "/") return []
    return rankByTextMatch(slashFilter, slashCommands, (cmd) => cmd.name)
  }, [slashMenuOpen, slashCommands, slashTriggerChar, slashFilter])
  const filteredSlashSkills = useMemo(() => {
    // Disk skills are listed only under the trigger their agent invokes them by.
    if (!skillTrigger || slashTriggerChar !== skillTrigger) return []
    if (!slashMenuOpen || availableSkills.length === 0) return []
    return rankByTextMatch(
      slashFilter,
      skillsForMenu(availableSkills, slashCommands, skillTrigger),
      (skill) => skill.name,
      (skill) => skill.id
    )
  }, [
    slashMenuOpen,
    availableSkills,
    slashCommands,
    skillTrigger,
    slashTriggerChar,
    slashFilter,
  ])
  // Extension slash commands (plan §8.5), after the agent's commands and the
  // disk skills; only on `/`. Handled in Codeg: choosing one removes its
  // `/name args` text and asks the extension, whose answer edits the draft
  // here (or runs a command / opens a panel there). Nothing is sent. While
  // extensions are off there are none and the menu behaves as before.
  // `spot` is where that request's `insertText` answer goes: the place its
  // `/name args` text was removed from, while the document is still the one
  // it was removed from; else the caret (collapsed, so a selection made
  // meanwhile is never replaced). Each request carries its own spot.
  const applyExtensionSlashResult = useCallback(
    (
      result: SlashCommandResult,
      spot: { doc: Editor["state"]["doc"]; pos: number } | null
    ) => {
      const handle = editorRef.current
      const editor = handle?.getEditor()
      if (!handle || !editor) return
      dropSend()
      if (result.kind === "replaceDraft") {
        handle.setText(result.text)
        handle.focus()
      } else if (result.kind === "insertText") {
        const pos =
          spot && spot.doc === editor.state.doc
            ? spot.pos
            : editor.state.selection.to
        editor.chain().setTextSelection(pos).run()
        // `\n` → hard breaks, as a paste or a quick message inserts.
        handle.insertTextAtCursor(result.text)
      } else {
        // `clear`: the `/name args` text is already gone.
        editor.commands.focus()
      }
      setComposerEmpty(isComposerEmpty(editor))
    },
    [dropSend]
  )
  const {
    rows: extensionSlashRows,
    available: extensionSlashAvailable,
    choose: chooseExtensionSlash,
  } = useExtensionSlashCommandRows({
    filter: slashFilter,
    conversationId: conversationId ?? null,
    folderPath: defaultPath ?? null,
    active: slashMenuOpen && slashTriggerChar === "/",
    captureContext: captureExtensionContext,
  })
  const slashAutocompleteCount =
    filteredSlashCommands.length +
    filteredSlashSkills.length +
    extensionSlashRows.length
  // `/` is fed by the agent's own command list, which only exists once the
  // connection is up — so while it is being established the panel shows a
  // loading row rather than nothing at all. Disk skills (Codex's `$` list,
  // Antigravity's `/` rows) never wait on a connection.
  const slashLoading =
    slashMenuOpen &&
    slashTriggerChar === "/" &&
    commandsLoading &&
    slashCommands.length === 0
  // Whether the panel is actually on screen — it renders for either rows or the
  // loading row, and that is also what makes it own the editor's nav keys.
  const slashMenuVisible =
    slashMenuOpen && (slashAutocompleteCount > 0 || slashLoading)

  // Keep the highlighted row inside the current result window. As the user
  // types and the filter narrows, the previously-highlighted index can point
  // past the end of the merged list (commands + experts), which would make
  // Enter/Tab a silent no-op. Clamp back to the last available row whenever
  // the count changes. Adjusted during render so no frame (and no key handler)
  // ever sees the out-of-range index.
  if (
    slashAutocompleteCount > 0 &&
    slashSelectedIndex >= slashAutocompleteCount
  ) {
    setSlashSelectedIndex(slashAutocompleteCount - 1)
  }

  // Keep the highlighted row visible inside the popup when keyboard navigation
  // pushes it past the scroll viewport. Without this the cursor silently runs
  // off the rendered area when the filtered list overflows `max-h`.
  const slashMenuListRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    // Nothing to keep in view while the panel holds only its loading row.
    if (!slashMenuOpen || slashAutocompleteCount === 0) return
    const container = slashMenuListRef.current
    if (!container) return
    // Rows by their marker, not by child position: the loading row can sit
    // above them (an agent's disk skills show while its commands still load).
    const el =
      container.querySelectorAll<HTMLElement>("[data-slash-row]")[
        slashSelectedIndex
      ]
    if (!el) return
    const elTop = el.offsetTop
    const elBottom = elTop + el.offsetHeight
    const viewTop = container.scrollTop
    const viewBottom = viewTop + container.clientHeight
    if (elTop < viewTop) {
      container.scrollTop = elTop
    } else if (elBottom > viewBottom) {
      container.scrollTop = elBottom - container.clientHeight
    }
  }, [slashMenuOpen, slashSelectedIndex, slashAutocompleteCount])

  // ── Editor-driven `/` (commands, plus Antigravity's and OpenCode's skills)
  // and `$` (Codex skills) trigger detection ──
  // The `@` mention panel is now owned by RichComposer; this only handles the
  // runtime-command menus. We inspect the text before the collapsed caret in the
  // current block: a `/` (any agent) or `$` (Codex) at the start or right after
  // whitespace, and not inside inline code / a code block, opens the menu.
  const detectSlashTrigger = useCallback(() => {
    const editor = editorRef.current?.getEditor()
    const close = () => {
      setSlashMenuOpen(false)
      setSlashTriggerChar(null)
    }
    if (!editor) return close()
    const { selection } = editor.state
    if (!selection.empty) return close()
    if (editor.isActive("code") || editor.isActive("codeBlock")) return close()
    const { $from } = selection
    const before = $from.parent.textBetween(
      0,
      $from.parentOffset,
      undefined,
      " "
    )
    const regex =
      skillTrigger === "$" ? /(^|\s)([/$])(\S*)$/ : /(^|\s)(\/)(\S*)$/
    const match = before.match(regex)
    if (!match) return close()
    const trigger = match[2] as "/" | "$"
    // Only a commands-only `/` is gated here. Its source is the agent's own
    // command list, which exists only once the connection is up — so an empty
    // list means "nothing to show" unless the connection is still coming, where
    // the panel opens on a loading row instead. A trigger that also lists disk
    // skills (Codex's `$`, Antigravity's and OpenCode's `/`) is deliberately
    // ungated: `useAgentSkills` reports an in-flight scan as an empty list, so
    // closing on empty would strand a trigger typed before the scan lands. Left
    // open, the panel simply stays hidden until the skills arrive and then fills
    // itself in — no second keystroke needed.
    // Extension commands (plan §8.5) keep it open as well: they exist
    // without any connection.
    if (
      trigger === "/" &&
      skillTrigger !== "/" &&
      slashCommands.length === 0 &&
      !commandsLoading &&
      !extensionSlashAvailable
    ) {
      return close()
    }
    slashTriggerFromRef.current =
      $from.pos - (match[2].length + match[3].length)
    setSlashTriggerChar(trigger)
    setSlashFilter(match[3])
    setSlashSelectedIndex(0)
    setSlashMenuOpen(true)
  }, [
    slashCommands.length,
    commandsLoading,
    skillTrigger,
    extensionSlashAvailable,
  ])

  useEffect(() => {
    detectSlashTriggerRef.current = detectSlashTrigger
  }, [detectSlashTrigger])

  const handleModeSelect = useCallback(
    (modeId: string) => {
      onModeChange?.(modeId)
    },
    [onModeChange]
  )

  // Close the runtime-command menu and clear the trigger.
  const closeSlashMenu = useCallback(() => {
    setSlashMenuOpen(false)
    setSlashTriggerChar(null)
  }, [])

  // Replace the live `/`-or-`$` token immediately before the caret with
  // an inline reference badge (+ a trailing space unless one already follows),
  // then close the menu. Used by both the command (`/`) and disk-skill (`$` for
  // Codex, `/` for Antigravity) selections — the badge serializes back to its
  // literal `/cmd` / `$skill` token on send (see invocation-reference /
  // referenceToMarkdown).
  const replaceTriggerWithReference = useCallback(
    (ref: ReferenceAttrs) => {
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      const { $from } = editor.state.selection
      const before = $from.parent.textBetween(
        0,
        $from.parentOffset,
        undefined,
        " "
      )
      const match = before.match(/(^|\s)([/$])(\S*)$/)
      const charAfter =
        $from.parentOffset < $from.parent.content.size
          ? $from.parent.textBetween(
              $from.parentOffset,
              $from.parentOffset + 1,
              undefined,
              " "
            )
          : ""
      const suffix = charAfter && /\s/.test(charAfter) ? "" : " "
      let chain = editor.chain().focus()
      if (match) {
        // Remove the live `/…` / `$…` token before the caret.
        const tokenLen = match[2].length + match[3].length
        chain = chain.deleteRange({ from: $from.pos - tokenLen, to: $from.pos })
      }
      chain = chain.insertReference(ref)
      if (suffix) chain = chain.insertContent(suffix)
      chain.run()
      closeSlashMenu()
    },
    [closeSlashMenu]
  )

  const handleSlashSelect = useCallback(
    (cmd: AvailableCommandInfo) => {
      replaceTriggerWithReference(commandToReference(cmd))
    },
    [replaceTriggerWithReference]
  )

  // Codex uses `$<id>`, other agents `/<id>` — matching the trigger prefix.
  const handleSkillAutocompleteSelect = useCallback(
    (skill: AgentSkillItem) => {
      replaceTriggerWithReference(skillToReference(skill, skillPrefix))
    },
    [replaceTriggerWithReference, skillPrefix]
  )

  // An extension slash command (plan §8.5): remove the live `/…` token and the
  // rest of its line (the command's `args`) first, close the menu, then ask
  // the extension with the draft as it was. Its answer comes back through
  // `applyExtensionSlashResult`; nothing is sent to the agent. When the
  // extension fails the request, the removed `/name args` text goes back
  // where it was (the caret when the draft changed meanwhile), so the user's
  // input is never lost. Only with a live `/` token right before a collapsed
  // caret: a menu left open while the caret moved elsewhere just closes,
  // deleting nothing.
  const handleExtensionSlashSelect = useCallback(
    (row: ExtensionSlashCommandRow) => {
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      const { selection } = editor.state
      const { $from } = selection
      const before = selection.empty
        ? $from.parent.textBetween(0, $from.parentOffset, undefined, " ")
        : ""
      const match = before.match(/(^|\s)(\/)(\S*)$/)
      const tokenFrom = match
        ? $from.pos - (match[2].length + match[3].length)
        : null
      // Only the token the menu's rows were listed for: a caret moved onto
      // another `/…` text (a path, an earlier command) deletes nothing.
      if (
        !match ||
        tokenFrom === null ||
        tokenFrom !== slashTriggerFromRef.current ||
        match[3] !== slashFilter
      ) {
        closeSlashMenu()
        return
      }
      const draft = serializeDocToText(editor.state.doc)
      // One character per inline leaf (a badge, a hard break), so string
      // offsets are document offsets; the line ends at the first leaf.
      const rest = $from.parent.textBetween(
        $from.parentOffset,
        $from.parent.content.size,
        undefined,
        "\n"
      )
      const lineEnd = rest.indexOf("\n")
      const argsText = lineEnd === -1 ? rest : rest.slice(0, lineEnd)
      const from = tokenFrom
      const to = $from.pos + argsText.length
      // Plain text only: the token and its args stop at the first leaf.
      const removed = editor.state.doc.textBetween(from, to)
      editor.chain().focus().deleteRange({ from, to }).run()
      const spot = { doc: editor.state.doc, pos: from }
      setComposerEmpty(isComposerEmpty(editor))
      closeSlashMenu()
      chooseExtensionSlash(row, {
        args: argsText.trim(),
        draft,
        onResult: (result) => applyExtensionSlashResult(result, spot),
        // Same placement as an `insertText` answer: back at its spot while
        // the draft is unchanged, else at the caret.
        onError: () =>
          applyExtensionSlashResult(
            { kind: "insertText", text: removed },
            spot
          ),
      })
    },
    [
      closeSlashMenu,
      chooseExtensionSlash,
      applyExtensionSlashResult,
      slashFilter,
    ]
  )

  // Plain-text rendering of the editor's current selection, for the right-click
  // Cut/Copy. Read straight from ProseMirror state (stable while the radix menu
  // holds DOM focus). Uses the same leaf mapping as send serialization
  // (`composerLeafText`: reference badges → their inline token, hard breaks →
  // newlines) so a copied selection reads back exactly like what is sent.
  const selectionPlainText = useCallback((editor: Editor): string => {
    const { from, to } = editor.state.selection
    if (from >= to) return ""
    return editor.state.doc.textBetween(from, to, "\n", composerLeafText)
  }, [])

  // The radix menu traps focus until it closes, so the clipboard write is
  // deferred (see copyTextFromMenu) — otherwise the non-secure execCommand
  // fallback can't focus its scratch textarea. Copy never mutates the document,
  // so a failed write loses nothing; we still surface it (the native menu was
  // suppressed) so the user can fall back to the keyboard.
  const handleContextCopy = useCallback(async () => {
    const editor = editorRef.current?.getEditor()
    if (!editor) return
    const text = selectionPlainText(editor)
    if (!text) return
    if (!(await copyTextFromMenu(text))) {
      toast.error(t("clipboardWriteFailed"))
    }
  }, [selectionPlainText, t])

  const handleContextCut = useCallback(async () => {
    if (locked) return
    const editor = editorRef.current?.getEditor()
    if (!editor) return
    // Capture the range up front so the post-write delete targets exactly what
    // was copied. Cut is atomic: the deferred clipboard write can fail in a
    // non-secure context, so the range is removed only once the write succeeds —
    // otherwise the selection is kept and the failure is surfaced (no data loss).
    const { from, to } = editor.state.selection
    await cutSelectionToClipboard({
      text: selectionPlainText(editor),
      copy: copyTextFromMenu,
      remove: () => editor.chain().focus().deleteRange({ from, to }).run(),
      onWriteFailed: () => toast.error(t("clipboardWriteFailed")),
    })
  }, [locked, selectionPlainText, t])

  const handleContextSelectAll = useCallback(() => {
    if (disabled) return
    const editor = editorRef.current?.getEditor()
    if (!editor) return
    editor.chain().focus().selectAll().run()
  }, [disabled])

  // A right click over the text picks up the token under the pointer first — an
  // address, a link, a path, a word — and selects it, so Cut/Copy and the
  // token's own row act on it without the user highlighting anything by hand. A
  // click inside a live selection leaves that selection alone, as a native text
  // field does. Capture phase because both menus read the selection as they
  // open: radix's on the way back up, and the native one (which takes over
  // wherever the custom menu is disabled) right after. Clicks on the chrome
  // around the editor — the action bar, the padding — are left alone; there is
  // no text under those to mean anything. A finger's is the system's to answer
  // (`touchMenu` stopped it), selection included.
  const handleComposerContextMenu = useCallback(
    (event: React.MouseEvent<HTMLDivElement>) => {
      if (event.isPropagationStopped()) return
      const editor = editorRef.current?.getEditor()
      const target = event.target
      const overText =
        editor && target instanceof Node && editor.view.dom.contains(target)
      if (!editor || !overText) {
        setContextToken(null)
        return
      }
      setContextToken(
        selectTokenForContextMenu(editor, event.clientX, event.clientY)
      )
    },
    []
  )

  // Opening the custom right-click menu: snapshot whether there's a selection
  // (gates Cut/Copy — the token selection above has usually just made one) and
  // refresh the quick-messages list. The editor keeps its selection while the
  // menu is open (`InactiveSelectionHighlight` keeps it painted too), so an
  // insert lands back where the right click was. Note the token selection makes
  // that an insert OVER the token: Paste and a quick message replace the
  // highlighted run, the way typing over any selection does.
  const handleContextMenuOpenChange = useCallback(
    (open: boolean) => {
      if (!open) {
        setContextToken(null)
        return
      }
      const editor = editorRef.current?.getEditor()
      setContextSelectionActive(editor ? !editor.state.selection.empty : false)
      menuShortcuts.refreshQuickMessages()
    },
    [menuShortcuts]
  )
  // To a finger the box is a text field like any other: the system's bubble has
  // Cut, Copy and Paste, and the "+" has the quick messages.
  const touchMenu = useTouchMenuGuard(always, handleContextMenuOpenChange)

  // Plain-text ("paste without formatting") paste, shared by the custom
  // right-click menu item and the Ctrl/⌘+Shift+V shortcut. Reads only the
  // clipboard's `text/plain` and inserts it verbatim via `pasteText` (no
  // Markdown/HTML re-parsing), so it strips any formatting a keyboard Ctrl+V
  // would preserve. The native context menu only appears over the
  // contenteditable text, so the blank chrome had no paste affordance — this
  // reproduces the shortcut everywhere in the box. Reading the clipboard happens
  // inside the menu-click / keydown user gesture, so the async Clipboard API has
  // the activation it needs.
  const pasteFromClipboard = useCallback(async () => {
    if (locked) return
    const editor = editorRef.current?.getEditor()
    if (!editor) return
    // The async clipboard read can be blocked at call time even though the API
    // exists (denied permission, browser policy), so track that: with the native
    // menu (and its Paste) suppressed to show this one, a silent failure would
    // leave the user with no feedback and no fallback.
    let readBlocked = false
    // Started before anything is awaited, so it still runs inside the gesture.
    const textRead = (async () => {
      try {
        return (await navigator.clipboard.readText()) ?? ""
      } catch {
        // Permission denied / unsupported / no activation — fall through to the
        // image path (a textless clipboard may still hold a screenshot).
        readBlocked = true
        return ""
      }
    })()
    // Files copied in Finder / Explorer reach the text API only as their
    // names: attach the files themselves instead, as a keyboard paste does.
    if (await attach.appendClipboardFiles()) return
    const text = await textRead
    if (text) {
      // Route through ProseMirror's own text paste so newlines, marks and the
      // editor's paste pipeline behave exactly like a keyboard paste.
      editor.view.focus()
      editor.view.pasteText(text)
      return
    }
    // No text — try a pasted image (screenshot), mirroring `handlePasteFiles`.
    try {
      const imageFiles = await imageFilesFromClipboardApi()
      if (imageFiles.length > 0) {
        await attach.appendFilesFromInput(imageFiles)
        return
      }
    } catch (error) {
      console.error("[MessageInput] context menu paste failed:", error)
      readBlocked = true
    }
    // Nothing landed. A blocked read leaves no visible result and no native menu
    // to retry from, so point the user at the keyboard shortcut. A merely empty
    // clipboard (read succeeded, returned "") stays a silent no-op as before.
    if (readBlocked) {
      toast.error(t("pasteUnavailable"))
    }
  }, [locked, attach, t])
  // Content is on its way from the first clipboard read on: counted as an
  // intake, so draft tidying never takes this composer for blank meanwhile.
  const handleContextPaste = useCallback(async () => {
    if (locked) return
    const settle = attach.beginIntake()
    try {
      await pasteFromClipboard()
    } finally {
      settle()
    }
  }, [attach, locked, pasteFromClipboard])

  // Bridges the composer's Ctrl/⌘+Shift+V key to the plain-text paste above.
  // Returns whether the shortcut was consumed: when disabled or when the async
  // clipboard read is available we take over (return true) so the composer
  // suppresses the browser's native rich paste; in a non-secure context (no
  // `readText`) we return false so the browser's own "paste and match style"
  // still works. The read runs inside this keydown gesture, so its activation
  // is preserved.
  const handlePlainPasteShortcut = useCallback((): boolean => {
    if (locked) return true
    if (!clipboardReadSupported) return false
    void handleContextPaste()
    return true
  }, [locked, clipboardReadSupported, handleContextPaste])

  useEffect(() => {
    if (!attachmentTabId) return

    const handleAttachFile = (event: Event) => {
      const customEvent = event as CustomEvent<AttachFileToSessionDetail>
      if (!customEvent.detail) return
      if (customEvent.detail.tabId !== attachmentTabId) return
      dropSend()
      const { path, range } = customEvent.detail
      // Drop the badge at the composer's current caret rather than the end, so
      // "add to chat" / "add file to chat" land where the user left off.
      if (range) {
        attach.appendFileRangeAttachment(path, range, { atCaret: true })
      } else {
        attach.appendResourceAttachments([path], { atCaret: true })
      }
    }

    window.addEventListener(ATTACH_FILE_TO_SESSION_EVENT, handleAttachFile)
    return () => {
      window.removeEventListener(ATTACH_FILE_TO_SESSION_EVENT, handleAttachFile)
    }
  }, [attach, attachmentTabId, dropSend])

  // Sidebar "add to session": drop a session mention badge — the very same
  // reference the `@` panel's Sessions group inserts — at the caret. Deduped by
  // uri like the file badges, so repeated menu clicks can't stack the same
  // `codeg://session/<id>` twice; the focus still lands in the composer either
  // way so the user sees where the badge went.
  useEffect(() => {
    if (!attachmentTabId) return

    const handleAttachSession = (event: Event) => {
      const customEvent = event as CustomEvent<AttachSessionToSessionDetail>
      if (!customEvent.detail) return
      if (customEvent.detail.tabId !== attachmentTabId) return
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      customEvent.detail.accepted = true
      const { reference } = sessionToSuggestion(customEvent.detail.conversation)
      if (
        reference.uri &&
        editorHasReference(editor, "session", reference.uri)
      ) {
        editor.commands.focus()
        return
      }
      dropSend()
      editor.chain().focus().insertReference(reference).insertContent(" ").run()
    }

    window.addEventListener(
      ATTACH_SESSION_TO_SESSION_EVENT,
      handleAttachSession
    )
    return () => {
      window.removeEventListener(
        ATTACH_SESSION_TO_SESSION_EVENT,
        handleAttachSession
      )
    }
  }, [attachmentTabId, dropSend])

  // Built-in browser "send to chat": an element the person picked, a
  // screenshot, the console. The block is page content — the backend already
  // capped it and headed it "data, not instructions" — and it rides the same
  // path a path-less pasted file takes: an inline badge whose bytes live in
  // `embeddedPayloadsRef` until send. The badge also carries the page's
  // address, so the message it is sent in can list the page under the bubble
  // the way it does when read back from the agent's record. An agent that does
  // not take embedded context gets the block as prose instead of silently
  // getting nothing; the picture goes through the ordinary image path, which
  // is capability-driven on its own.
  useEffect(() => {
    if (!attachmentTabId) return

    const handleAttachPage = (event: Event) => {
      const customEvent = event as CustomEvent<AttachPageToSessionDetail>
      const detail = customEvent.detail
      if (!detail) return
      if (detail.tabId !== attachmentTabId) return
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      dropSend()
      if (detail.text) {
        if (promptCapabilities.embedded_context) {
          attach.insertFileReferences(
            [
              {
                name: detail.label,
                ref: detail.uri,
                realBlock: {
                  type: "resource",
                  uri: detail.uri,
                  mime_type: "text/markdown",
                  text: detail.text,
                  blob: null,
                },
              },
            ],
            { atCaret: true }
          )
        } else {
          // As LITERAL text, node by node: `insertContent(string)` parses its
          // argument as HTML, and this block quotes the page's own markup —
          // which would be parsed away, or would turn a `<span data-reference>`
          // the page wrote into a real composer badge.
          const needsSpace = editorRef.current?.isEmpty() === false
          editor
            .chain()
            .focus("end")
            .insertContent(
              textToInlineContent(`${needsSpace ? "\n\n" : ""}${detail.text}`)
            )
            .run()
        }
      }
      if (detail.image) void attach.appendFilesFromInput([detail.image])
      // Read by the sender the moment `dispatchEvent` returns.
      detail.accepted = true
    }

    window.addEventListener(ATTACH_PAGE_TO_SESSION_EVENT, handleAttachPage)
    return () => {
      window.removeEventListener(ATTACH_PAGE_TO_SESSION_EVENT, handleAttachPage)
    }
  }, [attach, attachmentTabId, promptCapabilities.embedded_context, dropSend])

  useEffect(() => {
    if (!attachmentTabId) return

    const handleAppendText = (event: Event) => {
      const customEvent = event as CustomEvent<AppendTextToSessionDetail>
      if (!customEvent.detail) return
      if (customEvent.detail.tabId !== attachmentTabId) return
      const appendText = customEvent.detail.text
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      dropSend()
      // Append at the very end, separated by a space when the document isn't
      // empty (and doesn't already end in whitespace).
      const ed = editorRef.current
      const needsSpace = ed != null && !ed.isEmpty()
      editor
        .chain()
        .focus("end")
        .insertContent(`${needsSpace ? " " : ""}${appendText}`)
        .run()
    }

    window.addEventListener(APPEND_TEXT_TO_SESSION_EVENT, handleAppendText)
    return () => {
      window.removeEventListener(APPEND_TEXT_TO_SESSION_EVENT, handleAppendText)
    }
  }, [attachmentTabId, dropSend])

  const buildDraft = useCallback((): PromptDraft | null => {
    const editor = editorRef.current?.getEditor()
    // Authoritative prefix normalization at the send boundary. A skill / expert
    // badge freezes its `$`/`/` trigger at insert time and the agent can change
    // afterward; the agent-change effect re-stamps live, but doing it here too —
    // synchronously, before both the sent blocks and the display prose read the
    // doc — guarantees the wire text matches the current agent regardless of any
    // timing/ordering (Codex needs `$skill`, not the slash-command `/skill`).
    // Cheap: one small-doc walk, and no dispatch when nothing is stale.
    if (editor) {
      restampSkillPrefixes(editor, skillPrefix)
      restampExpertNames(editor, expertInvocation)
    }
    // Inline badges + prose → text/resource_link blocks (file mentions become
    // first-class ResourceLinks; agent/session/commit/skill stay inline text;
    // embedded badges are dropped here and re-added below from the payload map).
    const blocks: PromptInputBlock[] = editor ? docToPromptBlocks(editor) : []
    // Display/queue text is the SAME serialization as the sent prose, differing
    // only in that it KEEPS embedded-attachment badges inline (their real bytes
    // are appended below as a separate block; the send text drops the synthetic
    // uri, but the sender must still see the file they attached). For every other
    // kind of content it is byte-identical to what is sent, so the queue chip /
    // optimistic bubble can't diverge from the actual prose.
    const displayProse = editor
      ? serializeDocToDisplayText(editor.state.doc).trim()
      : ""
    // Append the real bytes-bearing block for every embedded-attachment badge
    // still present in the document, looked up by its `codeg://embedded/…` uri.
    // Walking the live doc (rather than a swap pass over a stored draft) means a
    // deleted badge's stale map entry is simply never emitted, and an undo that
    // resurrects a badge re-emits it — no pruning, and no orphan uri can leak.
    if (editor) {
      editor.state.doc.descendants((node) => {
        if (
          node.type.name === "reference" &&
          typeof node.attrs?.uri === "string" &&
          isEmbeddedReferenceUri(node.attrs.uri)
        ) {
          const real = embeddedPayloadsRef.current.get(node.attrs.uri)
          if (real) blocks.push(real)
        }
        return true
      })
    }
    if (blocks.length === 0 && attachments.length === 0) return null

    // `attachments` holds only images now — files live inline as badges above.
    // The wire encoding is capability-driven inside the hook (native `image`
    // block vs embedded `resource` blob), so an agent that advertises
    // `image: false` but `embedded_context: true` still receives the bytes it
    // accepts.
    blocks.push(...imagePromptBlocks())

    const displayText =
      displayProse ||
      `Attached ${attachments.length} attachment${attachments.length > 1 ? "s" : ""}`
    return { blocks, displayText }
  }, [
    attachments,
    skillPrefix,
    expertInvocation,
    imagePromptBlocks,
    embeddedPayloadsRef,
  ])

  // Clear the editor + attachments after a send / enqueue / save.
  const resetComposer = useCallback(() => {
    editorRef.current?.clear()
    setComposerEmpty(true)
    clearAttachments()
    closeSlashMenu()
    historyIndexRef.current = null
    historyDraftRef.current = null
  }, [clearAttachments, closeSlashMenu])

  // The editor stays editable while `disabled` (the agent is busy) so the user
  // can keep typing, but a plain send is blocked — only enqueue / queue-edit
  // save go through. Mirrors the legacy textarea's keydown guard.
  const canSend =
    isEditingQueueItem || (!linkDown && (!disabled || isPrompting))
  const sendHeld =
    onSendHeld && !isEditingQueueItem && !linkDown ? onSendHeld : null

  // The composer as it is now, for a send that runs later than its press: one
  // that waited for a dictated text, whose draft is what the box holds by
  // then, and async steering, which must compare against the current draft,
  // including images added or removed while delivery was awaiting
  // confirmation.
  const currentComposerRef = useRef({
    buildDraft,
    draftStorageKey: effectiveDraftStorageKey,
    hasUploadingImage,
    imagesToFiles,
    isPrompting,
    canSend,
  })
  // Only read in handlers, so syncing it after commit is early enough.
  useLayoutEffect(() => {
    currentComposerRef.current = {
      buildDraft,
      draftStorageKey: effectiveDraftStorageKey,
      hasUploadingImage,
      imagesToFiles,
      isPrompting,
      canSend,
    }
  })

  // Every way to send goes through here. While dictating it ends the recording
  // and sends once the text is in: how and where to is `send`'s, taken at the
  // press; what is sent is read then.
  const sendAfterDictation = useCallback(
    (send: () => void) => {
      const waits = interceptSend(() => {
        if (currentComposerRef.current.canSend) send()
        else toast.warning(tVoice("toasts.notSent"))
      })
      if (!waits) send()
    },
    [interceptSend, tVoice]
  )

  const sendDraft = useCallback(() => {
    const now = currentComposerRef.current
    // An image whose web/remote upload hasn't settled has no server-side uri
    // yet — the transport would strip its base64 and the backend would have
    // nothing to hydrate. Block ALL three branches below (send / enqueue /
    // queue-edit save; a queued block is sent verbatim later) until uploads
    // finish. The draft stays intact, so this is a "wait a moment", not a loss.
    if (now.hasUploadingImage) {
      toast.error(tAttach("attachUploadInProgress"))
      return
    }
    // Sent as they are, the agent would get no more of them than a name.
    if (now.imagesToFiles()) return
    const draft = now.buildDraft()
    if (!draft) return

    // Edit mode: save back to queue item
    if (isEditingQueueItem && onSaveQueueEdit) {
      onSaveQueueEdit(draft)
      resetComposer()
      return
    }

    // Prompting mode: enqueue instead of sending
    if (isPrompting && onEnqueue) {
      onEnqueue(draft, showModeSelector ? effectiveModeId : null)
      resetComposer()
      return
    }

    // Prompting with no queue to park the draft in (a canvas card). The backend
    // runs one prompt per turn and turns a second one away, so sending here
    // only ever bounced — after this composer had cleared itself for it, which
    // is how the message used to vanish. Keep it where it is instead: like the
    // upload gate above, a "wait a moment", not a loss.
    if (now.isPrompting && !onEnqueue) {
      toast.info(t("heldWhileResponding"), { id: HELD_WHILE_RESPONDING_TOAST })
      return
    }

    const taken = onSend(draft, showModeSelector ? effectiveModeId : null)
    if (taken === false) return
    if (effectiveDraftStorageKey) {
      clearMessageInputDraftV2(effectiveDraftStorageKey)
    }
    resetComposer()
  }, [
    tAttach,
    t,
    isEditingQueueItem,
    isPrompting,
    onSaveQueueEdit,
    onEnqueue,
    onSend,
    effectiveModeId,
    showModeSelector,
    effectiveDraftStorageKey,
    resetComposer,
  ])
  // How a message goes out that waited for something to run on is settled by
  // then, not as it was pressed.
  const currentSendRef = useRef<() => void>(() => {})
  const handleSend = useCallback(() => {
    if (sendHeld) {
      if (!hasSendableContent) return
      sendHeld(() => currentSendRef.current())
      return
    }
    if (!canSend) return
    if (onAttachmentsHeld && !isEditingQueueItem) {
      const blocks = buildDraft()?.blocks ?? []
      if (blocks.some(({ type }) => !PLAIN_BLOCKS.includes(type))) {
        onAttachmentsHeld(() => currentSendRef.current())
        return
      }
    }
    sendAfterDictation(sendDraft)
  }, [
    sendHeld,
    hasSendableContent,
    canSend,
    onAttachmentsHeld,
    isEditingQueueItem,
    buildDraft,
    sendAfterDictation,
    sendDraft,
  ])
  useLayoutEffect(() => {
    currentSendRef.current = handleSend
  }, [handleSend])

  // Mid-turn send over the session's live-feedback channel: a native push
  // inserts into the running turn; a pull-tool session records a waiting note
  // the agent reads on its next check (the copy is keyed on `steerChannel` so
  // neither overpromises). Awaited, unlike the synchronous send/enqueue
  // paths: the draft clears ONLY once the backend confirms the note was
  // recorded. One whose turn is over by then stays, as after any failure: it
  // was written for that turn, and the user says what becomes of it. Only what
  // the backend holds as a prompt by then goes to the queue. A draft that holds
  // more than plain text (image attachments, file badges) steers as its full
  // block list — the same encoding a normal send uses, which the native wire
  // carries verbatim — with the display text as the recorded note; nothing is
  // silently stripped. Only the native wire takes blocks: the pull path
  // rejects them as `NoActiveTurn` though the turn runs, so an attachment on a
  // pull session goes to the queue whole. Unsettled uploads are gated here
  // exactly like `handleSend` (no server-side uri to hydrate from yet), since
  // the enqueue fallback below bypasses its gate.
  const [steering, setSteering] = useState(false)
  const steerDraft = useCallback(async () => {
    if (!onSteer) return
    const now = currentComposerRef.current
    if (now.hasUploadingImage) {
      toast.error(tAttach("attachUploadInProgress"))
      return
    }
    if (now.imagesToFiles()) return
    const draft = now.buildDraft()
    if (!draft) return
    const sentEditor = editorRef.current?.getEditor()
    // Keep the whole edited draft: appending during delivery can retain text
    // already sent, but clearing or trimming it would discard the user's edits.
    const clearSentDraft = () => {
      const current = currentComposerRef.current
      if (
        current.draftStorageKey === effectiveDraftStorageKey &&
        editorRef.current?.getEditor() === sentEditor &&
        JSON.stringify(current.buildDraft()) === JSON.stringify(draft)
      ) {
        resetComposer()
      }
    }
    // `held`: the backend admitted the steer and holds it (plan §7.3), so
    // the queue takes its handle and approved display copy, not the draft.
    const enqueueInstead = (held?: HeldPrompt | null) => {
      if (!onEnqueue) return
      const modeId = showModeSelector ? effectiveModeId : null
      if (held) {
        onEnqueue(draftFromDisplayCopy(held.display), modeId, {
          promptHandle: held.handle,
        })
      } else {
        onEnqueue(draft, modeId)
      }
      clearSentDraft()
      toast.info(t("steerQueuedInstead"))
    }
    const payload = buildSteerPayload(draft)
    if (!payload) return
    setSteering(true)
    try {
      await onSteer(payload.text, payload.blocks)
      clearSentDraft()
    } catch (err) {
      if (err instanceof PromptDeniedError) {
        // An extension refused it, or the turn was stopped while it was
        // admitted: nothing was sent, the draft stays. Only a refusal is
        // worth telling about.
        if (!err.cancelled) {
          toast.error(tExt("steerDenied"), { description: err.reason })
        }
      } else if (isNoActiveTurnRejection(err)) {
        const held = heldPromptOf(err)
        if (held || (payload.blocks && steerChannel === "pull")) {
          enqueueInstead(held)
        } else {
          toast.info(tNote("turnEnded"))
        }
      } else {
        toast.error(
          t(steerChannel === "pull" ? "steerNoteFailed" : "steerFailed"),
          { description: toErrorMessage(err) }
        )
      }
    } finally {
      setSteering(false)
    }
  }, [
    onSteer,
    tAttach,
    onEnqueue,
    showModeSelector,
    effectiveModeId,
    effectiveDraftStorageKey,
    resetComposer,
    steerChannel,
    t,
    tExt,
    tNote,
  ])
  const turnsEndedRef = useRef(0)
  useLayoutEffect(() => {
    if (!isPrompting) turnsEndedRef.current += 1
  }, [isPrompting])
  const handleSteerClick = useCallback(() => {
    if (steering || linkDown) return
    const turnsEnded = turnsEndedRef.current
    sendAfterDictation(() => {
      if (turnsEndedRef.current === turnsEnded) {
        void steerDraft()
        return
      }
      // The turn it was for ended while the text was awaited, and another may
      // be running: it stays, as when the backend finds the turn over.
      toast.info(tNote("turnEnded"))
    })
  }, [steering, linkDown, sendAfterDictation, steerDraft, tNote])

  // Navigation/confirm/escape keys for the `/` (commands) and `$` (Codex skills)
  // runtime menu, routed from inside the editor (RichComposer.onExternalMenuKeyDown)
  // because ProseMirror's DOM handler fires before a host capture handler could.
  // Returns true for keys the menu consumed; false (e.g. a letter that filters)
  // lets normal editing proceed.
  const handleExternalMenuKeyDown = useCallback(
    (event: KeyboardEvent): boolean => {
      if (isImeCompositionKey(event)) return false
      if (!slashMenuVisible) return false
      if (event.key === "Escape") {
        closeSlashMenu()
        return true
      }
      if (slashAutocompleteCount === 0) {
        // Loading row: own the navigation/confirm keys so nothing submits or
        // moves the caret under an open panel, but insert nothing. Same
        // treatment the `@` panel gives its own stale state.
        return ["ArrowDown", "ArrowUp", "Enter", "Tab"].includes(event.key)
      }
      if (event.key === "ArrowDown") {
        setSlashSelectedIndex((i) =>
          i < slashAutocompleteCount - 1 ? i + 1 : 0
        )
        return true
      }
      if (event.key === "ArrowUp") {
        setSlashSelectedIndex((i) =>
          i > 0 ? i - 1 : slashAutocompleteCount - 1
        )
        return true
      }
      if (event.key === "Enter" || event.key === "Tab") {
        // The merged list is [commands, skills, extension commands].
        const entry = slashMenuEntryAt(
          slashSelectedIndex,
          {
            commands: filteredSlashCommands.length,
            skills: filteredSlashSkills.length,
          },
          extensionSlashRows
        )
        if (entry?.kind === "command") {
          handleSlashSelect(filteredSlashCommands[entry.index])
        } else if (entry?.kind === "skill") {
          const skill = filteredSlashSkills[entry.index]
          if (skill) handleSkillAutocompleteSelect(skill)
        } else if (entry?.kind === "extension") {
          handleExtensionSlashSelect(entry.row)
        }
        return true
      }
      return false
    },
    [
      slashMenuVisible,
      slashAutocompleteCount,
      slashSelectedIndex,
      filteredSlashCommands,
      filteredSlashSkills,
      extensionSlashRows,
      handleSlashSelect,
      handleSkillAutocompleteSelect,
      handleExtensionSlashSelect,
      closeSlashMenu,
    ]
  )

  // Escape cancels a queue edit. ProseMirror doesn't consume Escape, so it
  // bubbles up to this container handler. Skipped while the slash menu is open
  // (the editor handles that Escape to close the menu first).
  const handleContainerKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (isImeCompositionKey(e)) return
      if (
        isEditingQueueItem &&
        e.key === "Escape" &&
        !slashMenuVisible &&
        onCancelQueueEdit
      ) {
        e.preventDefault()
        onCancelQueueEdit()
      }
    },
    [isEditingQueueItem, slashMenuVisible, onCancelQueueEdit]
  )

  // Clicking (or tapping) the input's empty chrome — its padding, the blank
  // space below a short message, the gaps in the action bar — focuses the
  // editor at that point. See the hook for why it takes one event per pointer
  // kind, and why it is not gated on `disabled`.
  const chromeFocus = useComposerChromeFocus(editorRef)

  const hasImageAttachments = imageAttachments.length > 0
  const showDragActive = attach.isDragActive && !disabled

  // One line — "+", the text, the settings chip, send — until what it holds
  // has no room there, as the assistant's box (on the desktop as on a
  // phone): open (the text over its row of buttons) once the text takes a
  // second line, until it fits on one again or is gone (`useTextWrapped`),
  // and for an attachment, a queued message being edited, files dragged over
  // it, or a dictation. The focus, a short text, a menu leave it one line.
  // Same DOM in both shapes (see `ComposerFrame`), so the editor never
  // remounts. No floor: opened, it is as tall as its text and its row of
  // buttons, growing line by line from the one line.
  //
  // A suggested reply over the empty box is drawn as its text would be: on
  // the one line while it fits there (with its "Space to use" pill), open
  // once it does not (`SuggestionHint` says so, measured on the one line),
  // wrapping over as many lines as it takes — until it is taken, typed over
  // or withdrawn.
  const suggestionShown = offeredSuggestion !== null && composerEmpty
  // `SuggestionHint` is drawn only (aria-hidden, and the placeholder it
  // replaces is empty): what a screen reader hears of it is this id's text,
  // the editor's description while it is shown.
  const suggestionDescriptionId = useId()
  const [wideSuggestion, setWideSuggestion] = useState<string | null>(null)
  // Gone (taken, typed over, withdrawn): forgotten, so one shown again is
  // measured again.
  if (!suggestionShown && wideSuggestion !== null) setWideSuggestion(null)
  const suggestionOpen = suggestionShown && wideSuggestion === offeredSuggestion
  const onSuggestionOverflow = useCallback(
    () => setWideSuggestion(offeredSuggestion),
    [offeredSuggestion]
  )
  // The box's width changed while it was open for the suggestion: measured
  // on the one line again, where it may fit now.
  const onSuggestionRefit = useCallback(() => setWideSuggestion(null), [])
  const openAnyway =
    attachments.length > 0 ||
    isEditingQueueItem ||
    showDragActive ||
    suggestionOpen ||
    voiceUp
  const isBlankNow = useCallback(() => {
    const editor = editorRef.current?.getEditor()
    return editor ? isComposerEmpty(editor) : true
  }, [])
  const wrapped = useTextWrapped(editorRef, composerReady, openAnyway, {
    drawn: composerEmpty,
    now: isBlankNow,
  })
  const open = wrapped || openAnyway

  // The settings chip on the one line: the model, the effort and the mode
  // while the box is empty, as many as leave the text's cell its room
  // (`textCellRef`) — the agent's icon only once it holds text or a suggested
  // reply, which leaves the text the room. Whatever the focus. Open, every
  // value that fits.
  const textCellRef = useRef<HTMLDivElement | null>(null)
  const chipIconOnly = !open && (!composerEmpty || suggestionShown)
  // Only the rows it has: an empty one would still take its gap.
  const shapeOpen = useMemo(
    () =>
      composerOpenShape(
        OPEN_COLUMNS,
        [hasImageAttachments && "ctx", "editor"],
        voiceUp ? VOICE_BUTTONS : OPEN_BUTTONS
      ),
    [hasImageAttachments, voiceUp]
  )

  // The agent's settings — its config options, or the legacy mode list for an
  // agent that publishes none (the two never show together, see
  // `showModeSelector`) — as the one ordered list the settings chip edits.
  const sessionSettings = useMemo(
    () =>
      buildSessionSettings({
        configOptions: availableConfigOptions,
        modes: showModeSelector ? availableModes : [],
        currentModeId: showModeSelector ? (effectiveModeId ?? "") : null,
        modeTitle: t("modeLabel"),
      }),
    [
      availableConfigOptions,
      showModeSelector,
      availableModes,
      effectiveModeId,
      t,
    ]
  )
  const hasSettingValues = sessionSettings.some((setting) => setting.summary)
  const handleSessionSettingChange = useCallback(
    (target: SessionSettingTarget, value: string) => {
      if (target.type === "mode") handleModeSelect(value)
      else onConfigOptionChange?.(target.configId, value)
    },
    [handleModeSelect, onConfigOptionChange]
  )

  // Pressing send leaves the caret in the text, as the bar's buttons do.
  const keepCaret = dictating
    ? (event: React.MouseEvent) => event.preventDefault()
    : undefined
  // With the microphone there, an empty box has nothing to send and no send
  // button, which could only be disabled: the microphone has its place.
  const actionButtons = isEditingQueueItem ? (
    <div className="flex items-center gap-1">
      <Button
        onClick={onCancelQueueEdit}
        variant="ghost"
        size="icon"
        className="h-8 w-8"
        title={tQueue("cancelEdit")}
      >
        <X className="size-4" />
      </Button>
      <Button
        onMouseDown={keepCaret}
        onClick={handleSend}
        disabled={!hasSendableContent || sendPending}
        size="icon"
        className="h-8 w-8"
        title={tQueue("saveEdit")}
      >
        <Check className="size-4" />
      </Button>
    </div>
  ) : isPrompting && onCancel ? (
    onSteer && onEnqueue && hasSendableContent ? (
      // Sessions with a working live-feedback channel surface the mid-turn
      // actions that already exist but were keyboard-only/invisible: the
      // primary half of the split queues the draft (what Enter has always
      // done here), the dropdown sends it over the channel — a native push
      // inserts into the RUNNING turn, a pull-tool session records a waiting
      // note for the agent's next check (label keyed on `steerChannel`).
      // Without `onSteer` this branch stays pixel-identical to the
      // historical Stop-only form below.
      <div className="flex items-center gap-1">
        <Button
          onClick={onCancel}
          disabled={linkDown}
          variant="destructive"
          size="icon"
          className="h-8 w-8"
          title={t("cancel")}
        >
          <Square className="size-4" />
        </Button>
        <div className="flex items-center">
          <Button
            onMouseDown={keepCaret}
            onClick={handleSend}
            disabled={steering || linkDown || sendPending}
            size="icon"
            className="h-8 w-8 rounded-r-none"
            title={t("queueMessage")}
          >
            <Send className="size-4" />
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                disabled={steering || linkDown || sendPending}
                size="icon"
                className="h-8 w-5 rounded-l-none border-l border-primary-foreground/20"
                aria-label={t(
                  steerChannel === "pull" ? "steerAsNote" : "steerIntoTurn"
                )}
              >
                <ChevronUp className="size-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" side="top">
              <DropdownMenuItem
                onSelect={handleSteerClick}
                disabled={steering || linkDown || sendPending}
              >
                {/* Icon carries the same promise as the label: the bolt is
                    the instant insert, the clock is the note that waits —
                    the very glyph the notes strip uses for `pending`. */}
                {steerChannel === "pull" ? (
                  <Clock className="h-4 w-4" />
                ) : (
                  <Zap className="h-4 w-4" />
                )}
                {t(steerChannel === "pull" ? "steerAsNote" : "steerIntoTurn")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>
    ) : (
      <Button
        onClick={onCancel}
        disabled={linkDown}
        variant="destructive"
        size="icon"
        className="h-8 w-8"
        title={t("cancel")}
      >
        <Square className="size-4" />
      </Button>
    )
  ) : isAdmitting && onCancel ? (
    // The prompt is on screen but its turn has not started: extension hooks
    // are still admitting it. Stopping now means it is never sent (the draft
    // comes back to the composer).
    <Button
      onClick={onCancel}
      disabled={linkDown}
      variant="destructive"
      size="icon"
      className="h-8 w-8"
      title={t("cancel")}
      aria-label={t("cancel")}
    >
      <Square className="size-4" />
    </Button>
  ) : voice.visible && !hasSendableContent ? null : (
    <div className="flex items-center gap-1">
      <Button
        onMouseDown={keepCaret}
        onClick={handleSend}
        disabled={
          (disabled && !sendHeld) ||
          linkDown ||
          !hasSendableContent ||
          sendPending
        }
        size="icon"
        className="h-8 w-8"
        title={t("send")}
      >
        <Send className="size-4" />
      </Button>
    </div>
  )

  return (
    <div
      ref={containerRef}
      className="relative"
      // Marks this composer as a file-tree drop zone. On desktop Tauri's webview
      // swallows the HTML5 `drop`, so a dragged entry is committed from Tauri's
      // native drag-drop event by hit-testing the drop point; this attribute
      // lets that hit-test route the drop to this session's input (see the tree
      // tab's desktop commit). Absent when there's no tab to attach to.
      data-tree-drop-composer={attachmentTabId ?? undefined}
      // A theme's snow (or the like) lies on the box from here: the box
      // itself may sit in a wrapper that clips it.
      data-decor-part="composer-box"
      onKeyDown={handleContainerKeyDown}
      {...attach.containerDragProps}
    >
      {slashMenuVisible && (
        <div
          data-testid="slash-menu"
          data-decor-part="menu"
          className="absolute bottom-full left-0 right-0 mb-1 z-50 flex max-h-[min(16rem,40dvh)] flex-col overflow-hidden rounded-xl border border-border bg-popover shadow-lg"
        >
          {/* No search box: the user types the filter inline after `/` (like the
              `@` panel); navigation is routed from the editor's keydown. */}
          <div ref={slashMenuListRef} className="flex-1 overflow-y-auto p-1">
            {slashLoading && (
              // The connection is still coming up, so the agent hasn't named its
              // commands yet. Holding the panel open (instead of ignoring the
              // `/`) tells the user the list is on its way; the rows replace
              // this the moment `availableCommands` lands. The panel takes no
              // focus, so the wait is announced through a polite live region —
              // the same treatment the `@` panel gives its own loading state.
              <div role="status" aria-live="polite">
                <SelectorLoadingChip label={t("slashLoading")} />
              </div>
            )}
            {filteredSlashCommands.map((cmd, i) => (
              <button
                key={`cmd-${cmd.name}`}
                type="button"
                data-slash-row=""
                data-decor-part="menuItem"
                data-active={i === slashSelectedIndex}
                className={cn(
                  "flex w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-sm",
                  i === slashSelectedIndex
                    ? "bg-accent text-accent-foreground"
                    : "hover:bg-muted"
                )}
                onMouseDown={(e) => {
                  e.preventDefault()
                  handleSlashSelect(cmd)
                }}
              >
                <CommandOptionLabel
                  command={cmd}
                  skill={skillCommandNames.has(cmd.name)}
                  kindColumn={skillCommandNames.size > 0}
                />
              </button>
            ))}
            {filteredSlashSkills.map((skill, i) => {
              const absoluteIndex = filteredSlashCommands.length + i
              return (
                <button
                  key={`skill-${skill.scope}-${skill.id}`}
                  type="button"
                  data-slash-row=""
                  data-decor-part="menuItem"
                  data-active={absoluteIndex === slashSelectedIndex}
                  className={cn(
                    "flex w-full items-start gap-2 rounded-lg px-3 py-2 text-left text-sm",
                    absoluteIndex === slashSelectedIndex
                      ? "bg-accent text-accent-foreground"
                      : "hover:bg-muted"
                  )}
                  onMouseDown={(e) => {
                    e.preventDefault()
                    handleSkillAutocompleteSelect(skill)
                  }}
                >
                  <BookOpenText className="mt-0.5 size-4 shrink-0 text-primary/80" />
                  <div className="flex min-w-0 flex-1 items-center gap-2">
                    <span className="shrink-0 font-medium">{skill.name}</span>
                    <span
                      className="min-w-0 flex-1 truncate text-xs text-muted-foreground"
                      title={skill.description ?? undefined}
                    >
                      {skill.description ?? `${skillPrefix}${skill.id}`}
                    </span>
                  </div>
                </button>
              )
            })}
            {/* Extension slash commands (plan §8.5); nothing while
                extensions are off. */}
            <ExtensionSlashCommandRows
              filter={slashFilter}
              conversationId={conversationId ?? null}
              folderPath={defaultPath ?? null}
              rows={extensionSlashRows}
              selectedIndex={
                slashSelectedIndex -
                filteredSlashCommands.length -
                filteredSlashSkills.length
              }
              onChoose={handleExtensionSlashSelect}
            />
          </div>
        </div>
      )}
      {/* Attached, this group clips the composer and the folder/branch row
          below it into one rounded box (`overflow-hidden rounded-xl`); the
          drag-active ring rides the wrapper so it isn't clipped. Standalone it
          stays a plain block, never `display:contents`, because the row comes
          and goes under a mounted editor (on a cold start it appears once the
          restored tab's folder loads): some Blink builds (Chromium 111,
          WebView2 145; not Chrome 153) drop the layout boxes inside the chrome
          below, a size container (`@container`), when this ancestor flips
          between `contents` and a box in either direction, leaving the editor
          0x0 and unable to take input. */}
      <div
        className={cn(
          "block",
          folderBranchPickerAttached &&
            "overflow-hidden rounded-xl transition-colors",
          folderBranchPickerAttached &&
            showDragActive &&
            "ring-1 ring-primary/40"
        )}
      >
        <ContextMenu
          open={touchMenu.open}
          onOpenChange={touchMenu.onOpenChange}
        >
          {/* Disabled in non-secure web (no async clipboard read) so the native
              context menu — whose Paste still works over the editor text — is
              not suppressed. Desktop/secure-web get the full custom menu. */}
          <ContextMenuTrigger asChild disabled={!clipboardReadSupported}>
            <div
              {...chromeFocus}
              onPointerDownCapture={touchMenu.triggerProps.onPointerDownCapture}
              onKeyDownCapture={touchMenu.triggerProps.onKeyDownCapture}
              onContextMenuCapture={(event) => {
                touchMenu.triggerProps.onContextMenuCapture(event)
                handleComposerContextMenu(event)
              }}
              className={cn(
                // `codeg-composer-chrome` paints the text I-beam across the box's
                // blank areas (padding, the dead space below a short message, the
                // action-bar gaps) so the whole input reads as clickable-to-type;
                // interactive controls re-assert their own cursor (see globals.css).
                // Resting border uses `border-foreground/20` (a touch darker than
                // the default `border-input`, which is near-invisible at rest and
                // vanishes over a workspace background image); it adapts per theme
                // (dark ink in light mode, light ink in dark) and stays legible.
                // Focus still swaps to `border-ring` below.
                "codeg-composer-chrome codeg-composer-pill @container relative flex flex-col border border-foreground/15 bg-transparent transition-colors",
                // The assistant's box (`ComposerFrame`'s measure): round ends,
                // kept as it opens, and the focus on the border alone.
                COMPOSER_PILL_ROUND,
                // Standard focus ring — always shown when the composer is
                // focused (the plain default input style). `bg-background
                // ws-transparent-bg`: opaque surface normally, but with a
                // workspace-bg image the composer goes transparent to reveal the
                // real image like the rest of the canvas (no frosted treatment) —
                // the border stays. Off (no image) it's the plain background,
                // unchanged. When the folder/branch row is attached below, the
                // solid surface + an INSET focus ring live here so the shared
                // rounded box (clipped by the wrapper) reads as one control and
                // the ring isn't clipped away.
                folderBranchPickerAttached && "bg-background ws-transparent-bg",
                "focus-within:border-ring",
                // Active session, tiled across multiple sessions: a gradient
                // flows around the border to mark which tile is active — but ONLY
                // while the composer itself is not focused. Focusing it hides the
                // flow (globals.css) so the default focus ring above takes over.
                // A lone/non-tiled session (showActiveFlow=false) and inactive
                // tiles show the plain default border.
                showActiveFlow && "codeg-composer-flow",
                !folderBranchPickerAttached &&
                  showDragActive &&
                  "ring-1 ring-primary/40",
                className
              )}
            >
              {showActiveFlow && (
                <span aria-hidden="true" className="codeg-composer-flow-ring" />
              )}
              {/* 0.5rem in from the border and between the parts, the text
                  included (see `COMPOSER_FRAME_PAD`). */}
              <ComposerFrame
                open={open}
                line={hasSettingValues ? SHAPE_LINE : SHAPE_LINE_NO_VALUES}
                expanded={shapeOpen}
                className={COMPOSER_FRAME_PAD}
              >
                {hasImageAttachments ? (
                  // The strip keeps its own 0.5rem in (`px-2 pt-2`): out to
                  // the frame's edges, so its pictures stand where the text
                  // does (`COMPOSER_BLOCK_INSET`).
                  <div
                    className={cn("-mx-2 -mt-2 min-w-0", COMPOSER_BLOCK_INSET)}
                    style={{ gridArea: "ctx" }}
                  >
                    <ConversationContextBar
                      hasExtraContent={hasImageAttachments}
                      scrollEndTrigger={attachments.length}
                      extraContent={
                        <ComposerImageThumbnails
                          attachments={imageAttachments}
                          onRemove={attach.removeAttachment}
                          disabled={sendPending}
                        />
                      }
                    />
                  </div>
                ) : null}
                {/* The editor and a suggested reply over it share one cell
                    (`SuggestionHint`): as tall as the taller. */}
                <div
                  ref={textCellRef}
                  className={cn(
                    "grid min-w-0 grid-cols-[minmax(0,1fr)] *:col-start-1 *:row-start-1",
                    !open && COMPOSER_CELL_GAP
                  )}
                  style={{ gridArea: "editor" }}
                >
                  {suggestionShown && offeredSuggestion ? (
                    <>
                      <SuggestionHint
                        suggestion={offeredSuggestion}
                        hint={t("promptSuggestionHint")}
                        open={open}
                        onOverflow={onSuggestionOverflow}
                        onRefit={onSuggestionRefit}
                      />
                      {/* Out of flow (`sr-only`), so the cell is sized as
                          before. */}
                      <span id={suggestionDescriptionId} className="sr-only">
                        {offeredSuggestion} {t("promptSuggestionHint")}
                      </span>
                    </>
                  ) : null}
                  <RichComposer
                    ref={editorRef}
                    placeholder={shownPlaceholder}
                    ariaLabel={resolvedPlaceholder}
                    ariaDescribedBy={
                      suggestionShown && offeredSuggestion
                        ? suggestionDescriptionId
                        : undefined
                    }
                    promptSuggestion={offeredSuggestion}
                    autoFocus={autoFocus}
                    disabled={sendPending}
                    referenceSearch={referenceSearch}
                    mentionUiLabels={mentionUiLabels}
                    tabLabels={referenceGroupLabels}
                    // The `@` panel spans the whole composer and opens above it —
                    // the same box the `/` menu hangs off (this container), so the
                    // two read as one affordance.
                    mentionAnchorRef={containerRef}
                    knownInvocations={knownInvocations}
                    onChange={handleComposerChange}
                    onReady={handleComposerReady}
                    onSubmit={handleSend}
                    onFocus={handleEditorFocus}
                    onPasteFiles={attach.handlePasteFiles}
                    onDropFiles={attach.handleEditorDrop}
                    onPlainPaste={handlePlainPasteShortcut}
                    submitShortcut={shortcuts.send_message}
                    newlineShortcut={shortcuts.newline_in_message}
                    isExternalMenuOpen={slashMenuVisible}
                    onExternalMenuKeyDown={handleExternalMenuKeyDown}
                    onHistoryKeyDown={handleHistoryKeyDown}
                    // The box's old 15rem cap, less the action row and border,
                    // on the editor itself so it scrolls rather than being
                    // clipped; the text's padding by the shape (see
                    // `ComposerFrame`'s measure).
                    className={cn(
                      COMPOSER_EDITOR_MAX_HEIGHT,
                      open ? COMPOSER_TEXT_OPEN : COMPOSER_TEXT_LINE
                    )}
                  />
                </div>
                {voiceUp ? null : (
                  <>
                    <div className="flex" style={{ gridArea: "plus" }}>
                      <ComposerAddMenu
                        disabled={disabled}
                        attachments={attach}
                        // The assistant's "+", its glyph matched to the send
                        // button's paper plane: Lucide draws the plane across 20
                        // of its 24 units and the "+" across 14, so at the same
                        // 16px the "+" read smaller. At 20px the two read level;
                        // the stroke is thinned back to the plane's 1.33px.
                        triggerClassName={cn(
                          COMPOSER_HOVER_PILL,
                          "[&_svg]:size-5 [&_svg]:[stroke-width:1.6]"
                        )}
                        shortcuts={menuShortcuts}
                        slashCommands={slashCommands}
                        onAddFeedback={onAddFeedback}
                        feedbackAddDisabled={feedbackAddDisabled}
                        extensionItems={
                          <ExtensionAttachmentSourceItems
                            conversationId={conversationId ?? null}
                            folderPath={defaultPath ?? null}
                            onAttach={handleExtensionAttach}
                            captureContext={captureExtensionContext}
                          />
                        }
                      />
                    </div>
                    {/* Extension composer buttons (plan §8.5), in both shapes;
                    nothing while extensions are off — the part then takes
                    no room (`empty:hidden`, its gap a margin). */}
                    <div
                      className={cn(
                        "flex min-w-0 items-center gap-1 empty:hidden",
                        COMPOSER_CELL_GAP
                      )}
                      style={{ gridArea: "ext" }}
                    >
                      <ExtensionComposerActions
                        conversationId={conversationId ?? null}
                        folderPath={defaultPath ?? null}
                        disabled={disabled}
                        onInsertText={handleExtensionInsertText}
                        // One line: one button, so the text keeps its room in a
                        // narrow box (a canvas card).
                        collapsed={!open}
                      />
                    </div>
                  </>
                )}
                {!voiceUp && (hasAnySelector || agentPicker) && (
                  // Beside send, fitted to its room: values drop by
                  // priority (model, then mode, then effort) rather than all
                  // squeezing. On one line it reads the model, the effort and
                  // the mode, as many as leave the text its room, the mode
                  // dropped first — the agent's icon only while the box is
                  // written in (`chipIconOnly`).
                  <SessionSettingsPicker
                    agentType={agentType ?? null}
                    settings={sessionSettings}
                    loadingLabel={settingsLoadingLabel}
                    agentPicker={agentPicker}
                    onChange={handleSessionSettingChange}
                    // As writing in the box does: reconnects a session that
                    // dropped, so its settings load instead of missing.
                    onOpen={onFocus}
                    fit
                    brief={!open}
                    textRef={open ? undefined : textCellRef}
                    iconOnly={chipIconOnly}
                    slotClassName={COMPOSER_CELL_GAP}
                    slotStyle={{ gridArea: "capsule" }}
                  />
                )}
                {voiceUp ? (
                  <div className="min-w-0" style={{ gridArea: "voice" }}>
                    <VoiceBar voice={voice} textInset={COMPOSER_TEXT_INSET} />
                  </div>
                ) : voice.visible ? (
                  <div
                    className={cn("flex", COMPOSER_CELL_GAP)}
                    style={{ gridArea: "mic" }}
                  >
                    <VoiceButton
                      voice={voice}
                      // Its glyph matched to the send button's paper plane, as
                      // the "+" is: Lucide draws the microphone across 14 of
                      // its 24 units and the plane across 20. The stroke is
                      // thinned back to the plane's 1.33px.
                      className="[&_svg]:size-4.5 [&_svg]:[stroke-width:1.78]"
                    />
                  </div>
                ) : null}
                {actionButtons && (
                  <div
                    className={cn(
                      "flex",
                      COMPOSER_CELL_GAP,
                      // Beside the bar's buttons, under its live text.
                      voiceUp && "self-end"
                    )}
                    style={{ gridArea: "send" }}
                  >
                    {actionButtons}
                  </div>
                )}
              </ComposerFrame>
              {showDragActive && (
                <div className="pointer-events-none absolute inset-1 z-20 flex items-center justify-center rounded-md border border-dashed border-primary/50 bg-background/80 text-xs text-muted-foreground">
                  {t("dropFilesToAttach")}
                </div>
              )}
            </div>
          </ContextMenuTrigger>
          <ContextMenuContent>
            {contextToken && composerTokenOpenTarget(contextToken) !== null && (
              <>
                <ComposerTokenAction token={contextToken} />
                <ContextMenuSeparator />
              </>
            )}
            <ContextMenuItem
              disabled={locked || !contextSelectionActive}
              onSelect={() => void handleContextCut()}
            >
              <Scissors className="size-4" />
              {t("cut")}
            </ContextMenuItem>
            <ContextMenuItem
              disabled={!contextSelectionActive}
              onSelect={() => void handleContextCopy()}
            >
              <Copy className="size-4" />
              {t("copy")}
            </ContextMenuItem>
            <ContextMenuItem
              disabled={locked}
              onSelect={() => {
                void handleContextPaste()
              }}
            >
              <ClipboardPaste className="size-4" />
              {t("pasteAsPlainText")}
            </ContextMenuItem>
            <ContextMenuItem
              disabled={disabled}
              onSelect={() => handleContextSelectAll()}
            >
              <TextSelect className="size-4" />
              {t("selectAll")}
            </ContextMenuItem>
            <ContextMenuSeparator />
            <ContextMenuSub>
              <ContextMenuSubTrigger disabled={locked}>
                <MessageSquareText className="size-4" />
                {t("quickMessages")}
              </ContextMenuSubTrigger>
              <ContextMenuSubContent
                className="min-w-40 overflow-y-auto"
                style={{
                  maxWidth: "min(20rem, calc(100vw - 1rem))",
                  maxHeight:
                    "min(32rem, var(--radix-context-menu-content-available-height))",
                }}
              >
                {menuShortcuts.quickMessagesLoading &&
                menuShortcuts.quickMessages.length === 0 ? (
                  <div className="px-3 py-4 text-center text-xs text-muted-foreground">
                    {t("quickMessagesLoading")}
                  </div>
                ) : menuShortcuts.quickMessages.length === 0 ? (
                  <div className="px-3 py-4 text-center text-xs text-muted-foreground">
                    {t("quickMessagesEmpty")}
                  </div>
                ) : (
                  menuShortcuts.quickMessages.map((message) => (
                    <ContextMenuItem
                      key={message.id}
                      onSelect={() => menuShortcuts.insertQuickMessage(message)}
                    >
                      <span className="truncate">
                        {message.title || (
                          <span className="italic text-muted-foreground">
                            {t("quickMessageUntitled")}
                          </span>
                        )}
                      </span>
                    </ContextMenuItem>
                  ))
                )}
              </ContextMenuSubContent>
            </ContextMenuSub>
          </ContextMenuContent>
        </ContextMenu>
        {hasFolderBranchPicker && (
          // `px-2` mirrors the action bar so this row lines up with the composer
          // above. The row only renders while attached below the composer, so
          // it always takes the rounded-bottom box treatment. Pickers sit at the
          // left edge; which source the agent runs on, the context-usage circle
          // + agent connection status right-align at the trailing edge.
          <div className="flex items-center justify-between gap-2 rounded-b-xl px-2 pt-1 text-xs text-muted-foreground">
            {/* `ps-1` centres the folder icon on the "+" icon's column (u =
                `--spacing`, which canvas cards pin, hence no rem here). The
                "+" is a `size-8` square inside the composer's 1px border and
                the action bar's `px-2`, so its `size-4` icon is centred at
                1px + 2u + 4u; the folder chip's `size-3` icon sits behind this
                row's `px-2`, `ps-1`, the chip's 1px border and `px-1.5`:
                2u + 1u + 1px + 1.5u + 1.5u — the same 1px + 6u. Logical side,
                so it mirrors with the row in RTL. */}
            <div className="flex min-w-0 items-center gap-1 ps-1">
              <ConversationFolderBranchPicker
                tabId={attachmentTabId}
                override={folderPickerOverride}
              />
            </div>
            {/* The connection icon's trailing edge lines up with the plain
                send button's icon above: that `size-4` icon is centred in a
                `size-8` button (2u inset, u = `--spacing`) that sits INSIDE
                the composer's 1px border and the action bar's `px-2`, while
                this row sits outside the border — hence 2u + 1px on top of the
                row's `px-2`. (The live-feedback split ends in a narrower
                chevron trigger, so it doesn't line up there.) Padding, not a
                centring slot: the `size-3.5` heart would land 0.25u further in
                than the `size-4` send icon. Logical side, so it mirrors in
                RTL. It takes the room the pickers leave, for the source's
                name: that goes before the pickers have to shorten theirs. */}
            <div className="flex flex-1 items-center justify-end gap-3 pe-[calc(var(--spacing)*2+1px)]">
              {agentPicker?.source ? (
                <SourceMenuChip
                  agentType={agentType ?? null}
                  // What is being dictated, and a send that waits for it, go
                  // to the one it was begun with.
                  menu={
                    voiceUp || sendPending
                      ? { ...agentPicker.source, locked: true }
                      : agentPicker.source
                  }
                  blocked={agentPicker.sourceBlocked}
                />
              ) : null}
              {/* The session of another agent picked for the next message is
                  still to begin. */}
              {agentPicker?.next?.pending ? null : (
                <ComposerContextUsage
                  tabId={attachmentTabId ?? null}
                  agentType={agentType ?? null}
                />
              )}
              <ComposerConnectionStatus tabId={attachmentTabId ?? null} />
            </div>
          </div>
        )}
      </div>
      {!attach.showNativePaperclip && (
        <ServerFileBrowserDialog
          open={attach.serverFilePickerOpen}
          onOpenChange={attach.setServerFilePickerOpen}
          onSelect={attach.handleServerFilesSelected}
          initialPath={defaultPath ?? undefined}
        />
      )}
    </div>
  )
}
