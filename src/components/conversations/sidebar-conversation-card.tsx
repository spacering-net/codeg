"use client"

import {
  memo,
  useState,
  useCallback,
  type CSSProperties,
  type FocusEvent,
} from "react"
import {
  AtSign,
  Pencil,
  Trash2,
  Circle,
  SquarePen,
  Loader2,
  XCircle,
  Pin,
  PinOff,
  CheckCircle2,
  Info,
  ChevronRight,
  SquareTerminal,
  ListChecks,
  Hand,
  MessageCircleQuestionMark,
  ShieldCheck,
  Unlink,
  GitBranch,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { useTabStore } from "@/contexts/tab-context"
import { emitAttachSessionToSession } from "@/lib/session-attachment-events"
import type { DbConversationSummary, ConversationStatus } from "@/lib/types"
import { STATUS_ORDER } from "@/lib/types"
import { cn } from "@/lib/utils"
import { formatConversationTitle } from "@/lib/conversation-title"
import {
  ContextMenu,
  ContextMenuTrigger,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSub,
  ContextMenuSubTrigger,
  ContextMenuSubContent,
  ContextMenuSeparator,
} from "@/components/ui/context-menu"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
} from "@/components/ui/dialog"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import {
  HoverCard,
  HoverCardContent,
  HoverCardTrigger,
} from "@/components/ui/hover-card"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { ConversationStatusDot } from "./conversation-status-dot"
import {
  SidebarRelativeTime,
  type SidebarRelativeClock,
} from "./sidebar-relative-time"
import { SessionDetailsDialog } from "./session-details-dialog"
import { SidebarConversationHoverDetails } from "./sidebar-conversation-hover-details"
import { ConversationTagChips } from "./conversation-tag-chip"
import {
  ConversationTagContextSubmenu,
  NewConversationTagDialog,
} from "./conversation-tag-picker"
import { MoveToFolderContextSubmenu } from "./move-to-folder-menu"
import { ProjectIcon } from "./project-icon"
import { AgentIcon } from "@/components/agent-icon"
import { useIdentityAssistant } from "@/components/message/delegation-identity"
import { BotAvatar } from "@/components/personal-agent/bot-avatar"
import { useBranchChip, useResolvedTags } from "@/hooks/use-conversation-tags"
import type { BlockingPromptKind } from "@/lib/blocking-prompts"
import { useDetachAskConversation } from "./use-detach-ask-conversation"
import { ExtensionSessionMenuItems } from "@/components/extensions/mounts/session-actions"

/**
 * Horizontal indent added per delegation-nesting level. Chosen so a child's
 * agent-icon GLYPH left edge lands exactly under its parent's title TEXT start:
 * the gap from a row's rail axis to its title is `0.875rem`, and the icon glyph
 * is centred on the axis (half-width `0.375rem`), so one level must shift the
 * child axis right by `0.875 + 0.375 = 1.25rem` for `axis(child) − 0.375 =
 * title(parent)`. The root axis (`0.875rem`) and the axis→title gap (`0.875rem`)
 * are separate constants — don't fold them into this step.
 */
export const CONV_RAIL_DEPTH_STEP = "1.25rem"

/**
 * One look for every rail of the list, the message steps' timeline's: a 1px
 * hairline in `--activity-rail` — px, not rem, so the app zoom (which scales
 * the root font size) moves it with the rows but never thickens it. Each rail
 * sits at `axis − 0.5px`, so its centre is the axis the row's icon is centred
 * on.
 */
const CONV_RAIL_CLASS = "pointer-events-none absolute z-0 w-px bg-activity-rail"

/**
 * A rail's run down its row: exactly the row's 2rem slot, no more. Drawn in a
 * row's pill (1.9375rem, at the top of its slot), it reaches the 1px under
 * the pill; drawn in a box that is the whole slot (`fullHeight`), it is that
 * box. Never past it: the rail is translucent, so where two rows' rails
 * overlapped the join would show as a darker dot down the line.
 */
function railSpan(fullHeight: boolean): CSSProperties {
  return { top: 0, bottom: fullHeight ? 0 : "-0.0625rem" }
}

/**
 * Vertical guide rails for a delegation sub-session's ANCESTORS. A row at `depth`
 * draws one rail per ancestor level (axis 0 … depth−1), each a 1px line centred on
 * `axis(level) = 0.875rem + level·CONV_RAIL_DEPTH_STEP` from the row's left edge
 * — the same x as that ancestor row's own rail. Stacked across a contiguous
 * subtree they render each parent's rail as a single continuous vertical line
 * running down through all of its descendants, so a child's left rail lines up
 * exactly under its parent's instead of floating one indent step to the right.
 * The row's OWN rail — the one through its agent icon — is drawn separately at
 * `--conv-rail-axis` by the caller.
 *
 * Renders nothing for a root (depth 0). Shared with the list's sub-session
 * loading placeholder so the spine stays continuous while children are fetched.
 */
export function SubsessionAncestorRails({
  depth,
  fullHeight = false,
}: {
  depth: number
  /** Drawn in a box that is the row's whole slot (not in its pill). */
  fullHeight?: boolean
}) {
  if (depth <= 0) return null
  return (
    <>
      {Array.from({ length: depth }, (_, level) => (
        <span
          key={level}
          aria-hidden
          data-subsession-rail
          className={CONV_RAIL_CLASS}
          style={{
            ...railSpan(fullHeight),
            left: `calc(0.875rem + ${level} * ${CONV_RAIL_DEPTH_STEP} - 0.5px)`,
          }}
        />
      ))}
    </>
  )
}

/**
 * The conversation tab whose composer "add to session" writes into — the active
 * one — or null when no conversation tab is open. Reads the store imperatively so
 * it can serve both the menu's disabled state and the click itself.
 *
 * Deliberately no self-mention guard: the composer's own `@` panel lists every
 * session including the one being typed in, so the sidebar matches it.
 */
function resolveAttachTabId(): string | null {
  const { tabs, activeTabId } = useTabStore.getState()
  const activeTab = tabs.find((tab) => tab.id === activeTabId)
  if (!activeTab || activeTab.kind !== "conversation") return null
  return activeTab.id
}

/** Chips drawn inline — the branch chip included — before the rest fold into
 *  "+N". Two is what a default-width sidebar can afford beside a
 *  still-readable title; the chips shrink (and truncate) before the title
 *  gives up its minimum. */
const CARD_TAG_LIMIT = 2

/** How long the pointer must rest on a row before its details bubble opens.
 *  Long enough that sweeping the pointer down the list stays quiet. */
const HOVER_CARD_OPEN_DELAY_MS = 500
/** Grace period once the pointer leaves, so crossing the gap into the bubble
 *  (or a small wobble at the row edge) doesn't flicker it shut. */
const HOVER_CARD_CLOSE_DELAY_MS = 120

/**
 * Whether `target` was focused the KEYBOARD way.
 *
 * Radix's hover-card trigger opens on ANY focus — `onFocus:
 * composeEventHandlers(props.onFocus, context.onOpen)` — and its `excludeTouch`
 * filter covers only pointer enter/leave, never focus. So on a touch device,
 * tapping a conversation focuses the button inside the row, that focus bubbles
 * to the trigger, and the bubble opens a beat later with no pointer that could
 * ever leave and dismiss it. (Verified by A/B in headless Chrome with touch
 * emulation: without this guard the tap leaves the bubble stranded open.)
 *
 * Gating on `:focus-visible` keeps the keyboard path intact — tabbing onto a row
 * still opens it — while tap and mouse-click stay quiet; with a mouse the hover
 * path opens the bubble on its own anyway. Returning false lets the caller
 * default-prevent the event, which is what makes `composeEventHandlers` skip
 * Radix's own handler.
 *
 * The try/catch is for selector engines that reject the pseudo-class outright
 * rather than just never matching it; a throw reads as "not keyboard focus",
 * which is the quiet, tap-like default.
 */
function isKeyboardFocus(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  try {
    return target.matches(":focus-visible")
  } catch {
    return false
  }
}

interface SidebarConversationCardProps {
  conversation: DbConversationSummary
  isSelected: boolean
  isOpenInTab?: boolean
  timeLabel?: string
  relativeTimeAt?: string
  relativeTimeClock?: SidebarRelativeClock
  recent?: boolean
  projectId?: number
  projectName?: string
  branchName?: string | null
  onSelect: (id: number, agentType: string, folderId: number) => void
  onDoubleClick?: (id: number, agentType: string, folderId: number) => void
  onRename: (id: number, newTitle: string) => Promise<void>
  onDelete: (id: number, agentType: string, folderId: number) => Promise<void>
  onStatusChange: (id: number, status: ConversationStatus) => Promise<void>
  onNewConversation?: (folderId: number) => void
  onTogglePin?: (id: number, nextPinned: boolean) => void
  /** A folder was picked in the "Move to folder" submenu — the caller asks for
   *  confirmation. Offered on root regular and chat conversations only (a
   *  sub-session moves with its root). */
  onMoveToFolder?: (
    conversation: DbConversationSummary,
    folderId: number
  ) => void
  /** Opens Manage conversations on the folder this row is listed under.
   *  Offered on root folder conversations only: a chat — and a sub-session,
   *  which may hang under one — lives in no folder a scope there can name. */
  onManageConversations?: (conversation: DbConversationSummary) => void
  /** Delegation-tree nesting depth (0 = root). Drives the per-level indent. */
  depth?: number
  /** True when `child_count > 0`: the conversation has delegation children, so
   *  the expand chevron is shown. */
  hasChildren?: boolean
  /** Whether this conversation's sub-session subtree is currently expanded. */
  expanded?: boolean
  /** Toggle this conversation's sub-session subtree (lazily loads on expand). */
  onToggleExpand?: (id: number) => void
  /**
   * The agent is parked on a decision and will not move until the user acts:
   * which one, or `null`. Derived from the live connection rather than from
   * `conversation.status` — see `conversation-attention` — and passed DOWN by
   * the list, which holds the one subscription. A card subscribing on its own
   * would put a store listener on every visible row.
   */
  awaiting?: BlockingPromptKind | null
}

export const SidebarConversationCard = memo(function SidebarConversationCard({
  conversation,
  isSelected,
  isOpenInTab = false,
  timeLabel,
  relativeTimeAt,
  relativeTimeClock,
  recent = false,
  projectId = conversation.folder_id,
  projectName,
  branchName,
  onSelect,
  onDoubleClick,
  onRename,
  onDelete,
  onStatusChange,
  onNewConversation,
  onTogglePin,
  onMoveToFolder,
  onManageConversations,
  depth = 0,
  hasChildren = false,
  expanded = false,
  onToggleExpand,
  awaiting = null,
}: SidebarConversationCardProps) {
  const t = useTranslations("Folder.conversationCard")
  const ime = useImeGuard()
  const tSidebar = useTranslations("Folder.sidebar")
  const tStatus = useTranslations("Folder.statusLabels")
  const tDetails = useTranslations("Folder.sessionDetails")
  const tAsk = useTranslations("Folder.askConversations")
  const tCheck = useTranslations("Folder.checkConversations")
  const detachAsk = useDetachAskConversation()
  const timeLabelClassName = cn(
    "relative shrink-0 tabular-nums text-[0.71875rem]",
    isSelected
      ? "font-medium text-muted-foreground"
      : "font-normal text-muted-foreground/70"
  )
  const [renameOpen, setRenameOpen] = useState(false)
  const [deleteOpen, setDeleteOpen] = useState(false)
  const [detailsOpen, setDetailsOpen] = useState(false)
  const [renameValue, setRenameValue] = useState("")
  const [attachTabId, setAttachTabId] = useState<string | null>(null)
  const [hoverOpen, setHoverOpen] = useState(false)
  const [newTagOpen, setNewTagOpen] = useState(false)
  // Subscribes to tag DEFINITIONS only (rare), and re-resolves only when this
  // row's own `tag_ids` array changes — a status event elsewhere never lands.
  const tags = useResolvedTags(conversation.tag_ids)
  // Delegation sub-sessions (a child of another conversation) don't get the
  // hover quick actions: pinning a sub-agent run to the root Pinned section or
  // hand-toggling its status doesn't fit — its lifecycle is the sub-agent's. The
  // time / running badge then stays visible on hover (nothing swaps in for it).
  // Nor a branch chip, like they get no tags: their parent row carries it.
  const isSubsession = conversation.parent_id != null
  // An ask conversation ("ask about this selection") nests under the
  // conversation it was asked from like a sub-agent run, and can be turned
  // into an ordinary conversation from its menu. So does a check of one of
  // its messages, under the conversation it checks.
  const isAsk = conversation.kind === "ask"
  const isCheck = conversation.kind === "check"
  const branch = useBranchChip(isSubsession ? null : conversation.git_branch)

  const handleClick = useCallback(() => {
    onSelect(conversation.id, conversation.agent_type, conversation.folder_id)
  }, [
    onSelect,
    conversation.id,
    conversation.agent_type,
    conversation.folder_id,
  ])

  const handleDblClick = useCallback(() => {
    onDoubleClick?.(
      conversation.id,
      conversation.agent_type,
      conversation.folder_id
    )
  }, [
    onDoubleClick,
    conversation.id,
    conversation.agent_type,
    conversation.folder_id,
  ])

  // Snapshotted on open instead of subscribed: one card renders per visible
  // sidebar row, so a live `useTabStore` selector here would add a store
  // subscription — and a re-render on every tab switch — to each of them for a
  // value only the context menu reads. This snapshot drives the DISABLED STATE
  // only; the click re-resolves (see `handleAttachToSession`).
  const handleMenuOpenChange = useCallback((open: boolean) => {
    if (!open) return
    // The context menu takes the row over; drop the details bubble so the two
    // don't stack on the same spot.
    setHoverOpen(false)
    setAttachTabId(resolveAttachTabId())
  }, [])

  // See `isKeyboardFocus`: suppress Radix's open-on-focus unless the focus
  // really came from the keyboard, so clicking a row doesn't pop the bubble.
  const handleHoverTriggerFocus = useCallback((event: FocusEvent) => {
    if (!isKeyboardFocus(event.target)) event.preventDefault()
  }, [])

  const handleAttachToSession = useCallback(() => {
    // Re-resolved at click time rather than reused from the open-time snapshot:
    // the workspace's `mod+w` / `mod+tab` handler sits on `document`, and Radix
    // lets modifier combos through to it while the menu is open, so the active
    // tab really can change under an open menu. Posting to the stale id would
    // drop the badge into a closed (or now-background) composer and read to the
    // user as "nothing happened".
    const tabId = resolveAttachTabId()
    if (!tabId) return
    emitAttachSessionToSession({ tabId, conversation })
  }, [conversation])

  const handleRenameOpen = useCallback(() => {
    setRenameValue(conversation.title || "")
    setRenameOpen(true)
  }, [conversation.title])

  const handleRenameConfirm = useCallback(async () => {
    const trimmed = renameValue.trim()
    if (trimmed && trimmed !== conversation.title) {
      await onRename(conversation.id, trimmed)
    }
    setRenameOpen(false)
  }, [renameValue, conversation.id, conversation.title, onRename])

  const handleDeleteConfirm = useCallback(async () => {
    await onDelete(
      conversation.id,
      conversation.agent_type,
      conversation.folder_id
    )
    setDeleteOpen(false)
  }, [
    conversation.id,
    conversation.agent_type,
    conversation.folder_id,
    onDelete,
  ])

  const status = conversation.status as ConversationStatus
  // A blocked session is ALSO `in_progress`, so the answer wins the right slot:
  // "running" is true but useless there, while "waiting for you" is the one
  // thing the user has to act on. Everything else keeps its old precedence.
  const isAwaiting = awaiting != null
  const isRunning = status === "in_progress" && !isAwaiting
  const isCancelled = status === "cancelled" && !isAwaiting
  const isPinned = conversation.pinned_at != null
  const isCompleted = status === "completed"

  return (
    <>
      {/* Hover bubble: the row truncates to one line and says nothing about
          WHERE the session lives, so resting the pointer on it floats the
          folder / path / branch out to the right. Wrapping the ContextMenu (not
          the other way round) keeps the menu's trigger and this one on the same
          element — both are `asChild` Slots, so their props merge onto the row
          div below. */}
      <HoverCard
        open={hoverOpen}
        onOpenChange={setHoverOpen}
        openDelay={HOVER_CARD_OPEN_DELAY_MS}
        closeDelay={HOVER_CARD_CLOSE_DELAY_MS}
      >
        <ContextMenu onOpenChange={handleMenuOpenChange}>
          <ContextMenuTrigger asChild>
            <HoverCardTrigger asChild onFocus={handleHoverTriggerFocus}>
              <div
                className={cn(
                  "relative bg-sidebar ws-transparent-bg",
                  recent ? "h-[4.75rem] pb-1" : "h-[2rem]"
                )}
                data-recent-card={recent || undefined}
                data-conv-key={`${conversation.agent_type}:${conversation.id}`}
                // Per-level indent: shift the shared rail axis right by one step per
                // depth. Root rows (depth 0) leave the var untouched so they inherit
                // the list's `--conv-rail-axis: 0.875rem` and render exactly as
                // before; the rail, agent icon, status dot, and button padding all
                // key off this var so the whole row indents cohesively.
                style={
                  depth > 0
                    ? ({
                        "--conv-rail-axis": `calc(0.875rem + ${depth} * ${CONV_RAIL_DEPTH_STEP})`,
                        marginInlineStart: recent
                          ? `calc(${depth} * ${CONV_RAIL_DEPTH_STEP})`
                          : undefined,
                      } as CSSProperties)
                    : undefined
                }
              >
                <div
                  className={cn(
                    "group relative flex w-full items-center text-sidebar-foreground",
                    recent
                      ? "h-full rounded-lg border"
                      : "h-[1.9375rem] rounded-full",
                    recent &&
                      (isSelected
                        ? "border-sidebar-border"
                        : "border-transparent"),
                    "transition-colors duration-[120ms]",
                    isSelected
                      ? "bg-sidebar-primary/8"
                      : "hover:bg-[color-mix(in_oklab,var(--sidebar-accent),var(--sidebar-foreground)_2%)]"
                  )}
                >
                  <button
                    data-conversation-id={conversation.id}
                    onClick={handleClick}
                    onDoubleClick={handleDblClick}
                    className={cn(
                      "relative flex h-full min-w-0 flex-1 items-center gap-[0.625rem] text-left outline-none",
                      recent
                        ? "rounded-lg px-3 py-1 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
                        : "rounded-full pr-[0.25rem]"
                    )}
                    // Rail-axis-relative left padding (was a fixed `pl-7`): at depth 0
                    // this resolves to 0.875rem + 0.875rem = 1.75rem (= pl-7), so root
                    // rows are pixel-identical; deeper rows inherit the shifted var.
                    style={{
                      paddingLeft: recent
                        ? undefined
                        : "calc(var(--conv-rail-axis, 0.875rem) + 0.875rem)",
                    }}
                  >
                    {recent ? (
                      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                        <span className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
                          <ProjectIcon
                            projectId={projectId}
                            name={projectName || tDetails("none")}
                            className="size-4 text-[0.625rem]"
                          />
                          <span
                            className="min-w-0 flex-1 truncate"
                            title={projectName}
                          >
                            {projectName || tDetails("none")}
                          </span>
                          {relativeTimeClock && relativeTimeAt !== undefined ? (
                            <SidebarRelativeTime
                              timestamp={relativeTimeAt}
                              clock={relativeTimeClock}
                              className="shrink-0 tabular-nums"
                            />
                          ) : timeLabel ? (
                            <span className="shrink-0 tabular-nums">
                              {timeLabel}
                            </span>
                          ) : null}
                        </span>
                        <span
                          className={cn(
                            "truncate text-sm font-medium leading-5",
                            isOpenInTab && "text-primary"
                          )}
                        >
                          {formatConversationTitle(conversation.title) ||
                            t("untitledConversation")}
                        </span>
                        <span
                          className={cn(
                            "flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground",
                            !isSubsession && "group-hover:pr-8"
                          )}
                        >
                          <GitBranch
                            className={cn(
                              "size-3.5 shrink-0",
                              hasChildren &&
                                onToggleExpand &&
                                "group-hover:opacity-0 group-focus-within:opacity-0 [@media(hover:none)]:opacity-0"
                            )}
                            aria-hidden
                          />
                          <span
                            dir="ltr"
                            className="min-w-0 flex-1 truncate text-start"
                            title={branchName || undefined}
                          >
                            {branchName || tDetails("none")}
                          </span>
                          {conversation.source === "cli" && (
                            <SquareTerminal
                              className="size-3.5 shrink-0"
                              aria-label={tSidebar("cliBadge")}
                            />
                          )}
                          <span
                            className={cn(
                              "relative flex size-4 shrink-0 items-center justify-center",
                              !isSubsession && "group-hover:opacity-0"
                            )}
                          >
                            {conversation.assistant_id != null ? (
                              <SubsessionAssistantAvatar
                                id={conversation.assistant_id}
                                botUid={conversation.bot_uid ?? null}
                                name={conversation.assistant_name ?? ""}
                              />
                            ) : (
                              <AgentIcon
                                agentType={conversation.agent_type}
                                className="size-3.5"
                              />
                            )}
                            <ConversationStatusDot
                              status={status}
                              size="sm"
                              className="absolute -right-0.5 -bottom-0.5 ring-2 ring-sidebar"
                            />
                          </span>
                        </span>
                      </span>
                    ) : (
                      <>
                        {/* Ancestor guide rails (depth ≥ 1): keep each parent's vertical
                    line continuous down through this nested row, so the child's
                    left rail aligns under the parent's. */}
                        <SubsessionAncestorRails depth={depth} />
                        {/* This row's OWN rail, through its agent icon, at the (depth-
                    shifted) rail axis. */}
                        <span
                          aria-hidden
                          className={CONV_RAIL_CLASS}
                          style={{
                            ...railSpan(false),
                            left: "calc(var(--conv-rail-axis, 0.875rem) - 0.5px)",
                          }}
                        />
                        <div
                          className={cn(
                            "pointer-events-none absolute top-1/2 z-10 flex items-center justify-center",
                            // With children, the row hover (or focus) swaps this agent
                            // icon out for the expand chevron at the same spot — fade it
                            // so the two cross-fade in place. On touch (no hover) the
                            // chevron is always shown, so the icon is always hidden.
                            hasChildren &&
                              onToggleExpand &&
                              "transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0 [@media(hover:none)]:opacity-0"
                          )}
                          style={{
                            left: "var(--conv-rail-axis, 0.875rem)",
                            width: "0.875rem",
                            height: "0.875rem",
                            transform: "translate(-50%, -50%)",
                          }}
                          aria-hidden
                        >
                          {conversation.assistant_id != null ||
                          conversation.bot_uid != null ? (
                            <SubsessionAssistantAvatar
                              id={conversation.assistant_id ?? null}
                              botUid={conversation.bot_uid ?? null}
                              name={conversation.assistant_name ?? ""}
                            />
                          ) : (
                            <AgentIcon
                              agentType={conversation.agent_type}
                              className="h-[0.75rem] w-[0.75rem]"
                            />
                          )}
                          <ConversationStatusDot
                            status={status}
                            attention={awaiting}
                            size="sm"
                            className="absolute -right-0.5 -bottom-0.5 ring-2 ring-sidebar"
                            title={
                              awaiting
                                ? tSidebar(`statusAwaiting.${awaiting}`)
                                : undefined
                            }
                          />
                        </div>

                        {/* Grows into the free width only as far as its own text
                    (`max-w-max`), so the chips sit right after the title
                    rather than at the far end. A long title still yields
                    first: its basis is zero, so the chips take their width
                    before it takes the rest. */}
                        <span
                          className={cn(
                            "relative min-w-0 max-w-max flex-1 truncate text-[0.875rem] font-normal",
                            isOpenInTab && "text-primary"
                          )}
                        >
                          {formatConversationTitle(conversation.title) ||
                            t("untitledConversation")}
                        </span>
                        {/* Inline, inside the row's fixed 2rem height: the list's
                    virtualizer and rail geometry assume one line per row. The
                    full set of tags is in the hover bubble. Capped so the
                    title keeps 3.5rem (the cap counts the 0.375rem between
                    them): on a narrow sidebar the chips — not the title — give
                    way. A floor on the title would do the same, but would also
                    hold a short title's box open and push the chips off it. */}
                        <ConversationTagChips
                          tags={tags}
                          branch={branch}
                          max={CARD_TAG_LIMIT}
                          size="xs"
                          className="relative -ml-[0.25rem] max-w-[calc(100%-3.875rem)] shrink overflow-hidden"
                        />
                        {/* Started by `codeg-cli`: told apart from the window's
                    own, and found again with the Recent filter. An ask or a
                    check conversation is told apart from the sub-agent runs
                    it nests beside. */}
                        {conversation.source === "cli" ? (
                          <span
                            className="ml-auto inline-flex shrink-0 items-center"
                            title={tSidebar("cliBadge")}
                          >
                            <SquareTerminal
                              className="h-3 w-3 text-muted-foreground/60"
                              aria-hidden
                            />
                            <span className="sr-only">
                              {tSidebar("cliBadge")}
                            </span>
                          </span>
                        ) : isAsk ? (
                          <span
                            className="ml-auto inline-flex shrink-0 items-center"
                            title={tAsk("title")}
                          >
                            <MessageCircleQuestionMark
                              className="h-3 w-3 text-muted-foreground/60"
                              aria-hidden
                            />
                            <span className="sr-only">{tAsk("title")}</span>
                          </span>
                        ) : isCheck ? (
                          <span
                            className="ml-auto inline-flex shrink-0 items-center"
                            title={tCheck("title")}
                          >
                            <ShieldCheck
                              className="h-3 w-3 text-muted-foreground/60"
                              aria-hidden
                            />
                            <span className="sr-only">{tCheck("title")}</span>
                          </span>
                        ) : null}
                        {/* No mark for a conversation re-parented out of a removed
                    worktree (`origin_cwd`): the row stays quiet about it, and
                    the hover bubble names the original path instead. */}
                      </>
                    )}
                  </button>

                  {/* Expand/collapse affordance for delegation children. It overlays
                  the agent icon at the rail axis: idle shows the icon, and
                  hovering (or focusing) the row swaps in this chevron at the very
                  same spot while the icon fades. A sibling of the row button (HTML
                  forbids nested buttons) with `stopPropagation` so a toggle never
                  selects the row; pointer events stay off until revealed so a
                  click on the icon area still selects the row when not hovering. */}
                  {hasChildren && onToggleExpand && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation()
                        onToggleExpand(conversation.id)
                      }}
                      aria-label={
                        expanded
                          ? t("collapseSubsessions")
                          : t("expandSubsessions")
                      }
                      aria-expanded={expanded}
                      title={
                        expanded
                          ? t("collapseSubsessions")
                          : t("expandSubsessions")
                      }
                      className={cn(
                        "absolute z-20 flex items-center justify-center",
                        recent ? "bottom-2 h-4" : "top-0 bottom-0",
                        "cursor-pointer outline-none",
                        "opacity-0 pointer-events-none transition-opacity duration-150",
                        "group-hover:opacity-100 group-hover:pointer-events-auto",
                        "group-focus-within:opacity-100 group-focus-within:pointer-events-auto",
                        "[@media(hover:none)]:opacity-100 [@media(hover:none)]:pointer-events-auto"
                      )}
                      style={{
                        left: recent
                          ? "1.1875rem"
                          : "var(--conv-rail-axis, 0.875rem)",
                        width: "0.875rem",
                        transform: "translateX(-50%)",
                      }}
                    >
                      <ChevronRight
                        aria-hidden
                        className={cn(
                          "h-3 w-3 shrink-0 text-muted-foreground/70",
                          "transition-transform duration-200 ease-out",
                          expanded && "rotate-90"
                        )}
                      />
                    </button>
                  )}

                  {/* Right slot: sizes to its content — the time / status badge
                  normally, the two quick-action buttons (pin, done) on hover —
                  so it never reserves more width than what is actually shown
                  (the title reflows slightly on hover). Meta and buttons swap via
                  `display` (group-hover:hidden / group-hover:flex), which also
                  drops the hidden buttons out of the tab order and a11y tree. The
                  buttons are siblings of the row button — never nested — so their
                  clicks don't select the conversation; `tabIndex={-1}` keeps them
                  mouse-only (the context menu Pin/Unpin + Status is the keyboard/
                  AT-accessible path). */}
                  {/* pr-[0.375rem] + the list's px-1.5 (0.375rem) puts the time
                  badge / hover action buttons at a uniform 0.75rem inset from the
                  sidebar border — the same right edge as the section-header
                  actions, folder-header actions, and New chat / Search shortcut
                  badges. */}
                  <div
                    className={cn(
                      "flex shrink-0 items-center",
                      recent
                        ? "absolute right-3 bottom-1.5"
                        : "h-full pr-[0.375rem]"
                    )}
                  >
                    {!recent && (
                      <span
                        className={cn(
                          "flex items-center",
                          // Roots swap the badge out for the hover actions; sub-sessions
                          // have no actions, so keep the badge (incl. the running
                          // spinner) visible on hover.
                          !isSubsession && "group-hover:hidden"
                        )}
                      >
                        {awaiting != null ? (
                          <span
                            className="relative inline-flex shrink-0 items-center justify-center"
                            title={tSidebar(`statusAwaiting.${awaiting}`)}
                          >
                            <Hand
                              className="h-3.5 w-3.5 text-violet-700 dark:text-violet-300"
                              aria-hidden
                            />
                            <span className="sr-only">
                              {tSidebar(`statusAwaiting.${awaiting}`)}
                            </span>
                          </span>
                        ) : isRunning ? (
                          <span
                            className="relative inline-flex shrink-0 items-center justify-center"
                            title={tSidebar("statusRunningBadge")}
                          >
                            {/* The turn is on a span, not the icon: an SVG
                              element's transform animates on the main thread,
                              laying the page out every frame for as long as
                              the conversation runs. */}
                            <span
                              className="inline-flex animate-spin"
                              aria-hidden
                            >
                              <Loader2 className="h-3.5 w-3.5 text-amber-600 dark:text-amber-400" />
                            </span>
                            <span className="sr-only">
                              {tSidebar("statusRunningBadge")}
                            </span>
                          </span>
                        ) : isCancelled ? (
                          <span
                            className="relative inline-flex shrink-0 items-center justify-center"
                            title={tSidebar("statusCancelledBadge")}
                          >
                            <XCircle
                              className="h-3.5 w-3.5 text-destructive"
                              aria-hidden
                            />
                            <span className="sr-only">
                              {tSidebar("statusCancelledBadge")}
                            </span>
                          </span>
                        ) : relativeTimeClock &&
                          relativeTimeAt !== undefined ? (
                          <SidebarRelativeTime
                            timestamp={relativeTimeAt}
                            clock={relativeTimeClock}
                            className={timeLabelClassName}
                          />
                        ) : timeLabel ? (
                          <span className={timeLabelClassName}>
                            {timeLabel}
                          </span>
                        ) : null}
                      </span>
                    )}
                    {/* Hover quick actions — roots only (sub-sessions opt out above).
                    Default /90 is the lightest muted shade that still clears the
                    3:1 non-text-contrast bar over the row's hover background; hover
                    deepens to full foreground. The folder ⋯ button shares this
                    exact palette so all action icons stay a consistent two colors.
                    Each button is justify-end so its 14px glyph flushes to the
                    slot's right edge (0.75rem) — the same edge the default
                    time/status badge fills — instead of sitting ~5px in as a
                    centred icon in a transparent box would. */}
                    {!isSubsession && (
                      <div className="hidden items-center gap-px group-hover:flex">
                        {onTogglePin && (
                          <button
                            type="button"
                            tabIndex={-1}
                            onClick={(e) => {
                              e.stopPropagation()
                              onTogglePin(conversation.id, !isPinned)
                            }}
                            title={isPinned ? t("unpin") : t("pin")}
                            aria-label={isPinned ? t("unpin") : t("pin")}
                            className={cn(
                              "flex h-6 w-6 shrink-0 items-center justify-end rounded-[0.375rem]",
                              "cursor-pointer outline-none transition-colors duration-150",
                              "text-muted-foreground/90 hover:text-sidebar-foreground"
                            )}
                          >
                            {isPinned ? (
                              <PinOff className="h-[0.875rem] w-[0.875rem]" />
                            ) : (
                              <Pin className="h-[0.875rem] w-[0.875rem]" />
                            )}
                          </button>
                        )}
                        <button
                          type="button"
                          tabIndex={-1}
                          onClick={(e) => {
                            e.stopPropagation()
                            onStatusChange(
                              conversation.id,
                              isCompleted ? "in_progress" : "completed"
                            )
                          }}
                          title={isCompleted ? t("reopen") : t("markCompleted")}
                          aria-label={
                            isCompleted ? t("reopen") : t("markCompleted")
                          }
                          className={cn(
                            "flex h-6 w-6 shrink-0 items-center justify-end rounded-[0.375rem]",
                            "cursor-pointer outline-none transition-colors duration-150",
                            "text-muted-foreground/90 hover:text-sidebar-foreground"
                          )}
                        >
                          <CheckCircle2 className="h-[0.875rem] w-[0.875rem]" />
                        </button>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            </HoverCardTrigger>
          </ContextMenuTrigger>
          <ContextMenuContent>
            {onNewConversation && (
              <>
                <ContextMenuItem
                  onSelect={() => onNewConversation(conversation.folder_id)}
                >
                  <SquarePen className="h-4 w-4" />
                  {t("newConversation")}
                </ContextMenuItem>
                <ContextMenuSeparator />
              </>
            )}
            <ContextMenuItem onSelect={handleRenameOpen}>
              <Pencil className="h-4 w-4" />
              {t("rename")}
            </ContextMenuItem>
            {onTogglePin && (
              <ContextMenuItem
                onSelect={() => onTogglePin(conversation.id, !isPinned)}
              >
                {isPinned ? (
                  <PinOff className="h-4 w-4" />
                ) : (
                  <Pin className="h-4 w-4" />
                )}
                {isPinned ? t("unpin") : t("pin")}
              </ContextMenuItem>
            )}
            <ContextMenuItem onSelect={() => setDetailsOpen(true)}>
              <Info className="h-4 w-4" />
              {tDetails("menuLabel")}
            </ContextMenuItem>
            {/* Mirrors the file tree's "add to session": inserts an `@`-style
              mention of THIS conversation into the active session's composer.
              Disabled only when no conversation tab is open — there is no
              composer to write into then. */}
            <ContextMenuItem
              onSelect={handleAttachToSession}
              disabled={!attachTabId}
            >
              <AtSign className="h-4 w-4" />
              {t("attachToCurrentSession")}
            </ContextMenuItem>
            {(isAsk || isCheck) && (
              <ContextMenuItem onSelect={() => detachAsk(conversation.id)}>
                <Unlink className="h-4 w-4" />
                {tAsk("convertToRegular")}
              </ContextMenuItem>
            )}
            <ContextMenuSeparator />
            {/* Sub-sessions opt out like they do of pinning: a sub-agent run
                is not a conversation the user files away, and the sidebar
                filter only ever matches root rows. */}
            {!isSubsession && (
              <ConversationTagContextSubmenu
                conversationId={conversation.id}
                folderId={conversation.folder_id}
                tagIds={conversation.tag_ids}
                onNewTag={() => setNewTagOpen(true)}
              />
            )}
            <ContextMenuSub>
              <ContextMenuSubTrigger>
                <Circle className="h-4 w-4" />
                {t("status")}
              </ContextMenuSubTrigger>
              <ContextMenuSubContent>
                {STATUS_ORDER.filter((s) => s !== conversation.status).map(
                  (s) => (
                    <ContextMenuItem
                      key={s}
                      onSelect={() => onStatusChange(conversation.id, s)}
                    >
                      <ConversationStatusDot status={s} />
                      {tStatus(s)}
                    </ContextMenuItem>
                  )
                )}
              </ContextMenuSubContent>
            </ContextMenuSub>
            {onMoveToFolder &&
              !isSubsession &&
              (conversation.kind === "regular" ||
                conversation.kind === "chat") && (
                <MoveToFolderContextSubmenu
                  currentFolderId={conversation.folder_id}
                  onPick={(folderId) => onMoveToFolder(conversation, folderId)}
                />
              )}
            {onManageConversations &&
              !isSubsession &&
              conversation.kind !== "chat" && (
                <>
                  <ContextMenuSeparator />
                  <ContextMenuItem
                    onSelect={() => onManageConversations(conversation)}
                  >
                    <ListChecks className="h-4 w-4" />
                    {tSidebar("folderHeaderMenu.manageConversations")}
                  </ContextMenuItem>
                </>
              )}
            {/* Extension session actions (plan §8.5); nothing while
                extensions are off. */}
            <ExtensionSessionMenuItems
              variant="context"
              conversationId={conversation.id}
              folderId={conversation.folder_id}
              // A panel the action opens sees the current conversation:
              // open this row's first, the way its click does.
              onOpenConversation={handleClick}
            />
            <ContextMenuSeparator />
            <ContextMenuItem
              variant="destructive"
              onSelect={() => setDeleteOpen(true)}
            >
              <Trash2 className="h-4 w-4" />
              {t("delete")}
            </ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
        {/* Inert to the pointer. Radix keeps a hover card open for as long as a
            text selection exists anywhere in the document — its content mounts a
            `pointerup` listener that latches `hasSelectionRef` off
            `document.getSelection()`, and `handleClose` then refuses to close
            until the content unmounts, which it can't, because it won't close.
            With one card per sidebar row that deadlock strands bubbles: select a
            snippet anywhere in the app, click on a bubble, and it stays pinned
            while the next row opens another beside it. Making the bubble
            unpointable means every press lands outside it, so the dismissable
            layer tears it down before that listener can latch — and a bubble
            that only ever wants to vanish when the pointer moves away has
            nothing to interact with anyway. Trade-off: the primitive's
            `overflow-y-auto` can't be scrolled here, so on a very short window
            the tail of a tall bubble is clipped rather than reachable. */}
        <HoverCardContent className="pointer-events-none">
          <SidebarConversationHoverDetails conversation={conversation} />
        </HoverCardContent>
      </HoverCard>

      <Dialog open={renameOpen} onOpenChange={setRenameOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("renameConversation")}</DialogTitle>
          </DialogHeader>
          <Input
            value={renameValue}
            onChange={(e) => setRenameValue(e.target.value)}
            {...ime.props}
            onKeyDown={(e) => {
              if (ime.isComposing(e)) return
              if (e.key === "Enter") handleRenameConfirm()
            }}
            autoFocus
          />
          <DialogFooter>
            <Button variant="outline" onClick={() => setRenameOpen(false)}>
              {t("cancel")}
            </Button>
            <Button onClick={handleRenameConfirm}>{t("save")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <AlertDialog open={deleteOpen} onOpenChange={setDeleteOpen}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("deleteConversationTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("deleteConversationDescription", {
                title:
                  formatConversationTitle(conversation.title) ||
                  t("untitledConversation"),
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction onClick={handleDeleteConfirm}>
              {t("delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {detailsOpen && (
        <SessionDetailsDialog
          open
          onOpenChange={setDetailsOpen}
          summary={conversation}
        />
      )}

      {/* A sibling of the menu, mounted only while open: the menu unmounts
          its content on select, and one dormant dialog per sidebar row would
          be all cost. */}
      {newTagOpen && (
        <NewConversationTagDialog
          open
          onOpenChange={setNewTagOpen}
          conversationId={conversation.id}
          folderId={conversation.folder_id}
        />
      )}
    </>
  )
})

/** A sub-session run as an assistant shows the assistant's avatar where the
 *  agent icon goes: its current look from the store, or the generic assistant
 *  glyph for a row the store does not hold. */
function SubsessionAssistantAvatar({
  id,
  botUid,
  name,
}: {
  id: number | null
  botUid: string | null
  name: string
}) {
  const assistant = useIdentityAssistant({ assistantId: id, botUid })
  return (
    <BotAvatar
      avatar={assistant?.avatar ?? null}
      name={assistant?.name ?? name}
      size={14}
    />
  )
}
