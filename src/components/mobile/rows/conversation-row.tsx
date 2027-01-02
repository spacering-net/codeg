"use client"

import { memo, useRef, type ComponentType } from "react"
import {
  CircleHelp,
  CirclePause,
  ClipboardList,
  Clock,
  Folder,
  Hourglass,
  Loader2,
  MessageCircle,
  ShieldAlert,
  X,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { AgentIcon } from "@/components/agent-icon"
import { waitsForBackgroundWork } from "@/lib/background-work"
import { useLongPressToOpenMenu } from "@/hooks/use-long-press-to-open-menu"
import {
  conversationOutcome,
  type ConversationOutcome,
} from "@/lib/conversation-outcome"
import { formatConversationTitle } from "@/lib/conversation-title"
import { isUnread } from "@/lib/conversation-read"
import {
  folderTitleTintVars,
  normalizeFolderThemeColor,
} from "@/lib/theme-presets"
import type {
  AgentType,
  DbConversationSummary,
  FolderDetail,
  InboxItem,
} from "@/lib/types"
import { resetClock } from "@/lib/usage-limits/format"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useInboxStore } from "@/stores/inbox-store"

import { useSharedNow } from "../use-shared-now"
import { formatRowDuration, formatRowTime } from "./row-time"

/** What waits on the owner, as a row says it. */
export type RowBlockKind =
  | "permission"
  | "question"
  | "plan"
  /** What to go on with: its source can't be used. */
  | "source"
  | "other"

type UnfinishedKind = Extract<
  ConversationOutcome,
  "failed" | "interrupted" | "stopped"
>

/** Where a row's conversation is, as its avatar's badge and its time say. */
export type RowState =
  | { kind: "needs"; block: RowBlockKind; since: number | null }
  | { kind: "running"; since: number | null }
  /** Its turn has ended, and sub-agents it started still work. */
  | { kind: "background" }
  /** Stopped, and goes on by itself then. */
  | { kind: "waiting"; until: number }
  /** Its turn ended without finishing (see `conversationOutcome`). */
  | { kind: UnfinishedKind }
  | { kind: "idle" }

/** One row of a phone conversation list: the conversation as the list knows
 *  it, and its inbox entry when it has one (what it waits on, runs, ended). */
export interface ConversationRowData {
  id: number
  folderId: number
  agentType: AgentType
  title: string | null
  isChat: boolean
  branch: string | null
  state: RowState
  unread: boolean
  /** When it last moved: the wait began, the turn ended, the last update. */
  at: number | null
  /** When its latest turn ended: what "mark read" reports as seen. */
  turnEndedAt: number | null
  pinned: boolean
  /** Marked completed by the person. */
  completed: boolean
}

function parseTime(value: string | null | undefined): number | null {
  if (!value) return null
  const at = Date.parse(value)
  return Number.isFinite(at) ? at : null
}

function blockKindOf(kind: string): RowBlockKind {
  switch (kind) {
    case "permission":
    case "question":
    case "plan":
    case "source":
      return kind
    default:
      return "other"
  }
}

/** How the turn of a row the inbox lists as cancelled ended. The conversation
 *  may not be loaded, or be behind the inbox: then an error says it failed. */
function unfinishedKindOf(
  conv: DbConversationSummary | undefined,
  item: InboxItem
): UnfinishedKind {
  const outcome = conv && conversationOutcome(conv)
  if (
    outcome === "failed" ||
    outcome === "interrupted" ||
    outcome === "stopped"
  )
    return outcome
  return item.last_error != null ? "failed" : "stopped"
}

/**
 * A row's data from what is known of the conversation: the inbox's entry
 * (live — waits, running turns, unseen ends) wins over the list's summary,
 * which says the rest (its branch, its tags' owner, when it was last used).
 * `readThrough`: the end of the latest of its turns marked read here, which
 * neither may know of yet.
 */
export function conversationRowOf(
  conv: DbConversationSummary | undefined,
  item: InboxItem | undefined,
  readThrough?: number
): ConversationRowData | null {
  const id = item?.conversation_id ?? conv?.id
  if (id == null) return null
  let state: RowState = { kind: "idle" }
  if (item?.bucket === "needs_you") {
    state = {
      kind: "needs",
      block: blockKindOf(item.blocking?.kind ?? ""),
      since: parseTime(item.blocking?.since),
    }
  } else if (conv && waitsForBackgroundWork(conv)) {
    state = { kind: "background" }
  } else if (item?.bucket === "running") {
    state = { kind: "running", since: parseTime(item.running_since) }
  } else if (item?.bucket === "cancelled") {
    state = { kind: unfinishedKindOf(conv, item) }
  }
  const at =
    state.kind === "needs" && state.since != null
      ? state.since
      : (item?.turn_ended_at ??
        conv?.turn_ended_at ??
        parseTime(item?.updated_at ?? conv?.updated_at))
  const turnEndedAt = item?.turn_ended_at ?? conv?.turn_ended_at ?? null
  const readHere =
    turnEndedAt != null && readThrough != null && turnEndedAt <= readThrough
  return {
    id,
    folderId: item?.folder_id ?? conv?.folder_id ?? 0,
    agentType: item?.agent_type ?? (conv?.agent_type as AgentType),
    title: conv?.title ?? item?.title ?? null,
    isChat: (item?.kind ?? conv?.kind) === "chat",
    branch: conv?.git_branch ?? null,
    state,
    unread: !readHere && (item ? item.unread : conv ? isUnread(conv) : false),
    at,
    turnEndedAt,
    pinned: conv?.pinned_at != null,
    completed: conv?.status === "completed",
  }
}

const BLOCK_ICONS: Record<
  RowBlockKind,
  ComponentType<{ className?: string }>
> = {
  permission: ShieldAlert,
  question: CircleHelp,
  plan: ClipboardList,
  source: CirclePause,
  other: ShieldAlert,
}

function StateBadge({ state }: { state: RowState }) {
  if (state.kind === "idle") return null
  let Icon: ComponentType<{ className?: string }>
  let tone: string
  if (state.kind === "needs") {
    Icon = BLOCK_ICONS[state.block]
    tone = "bg-amber-500"
  } else if (state.kind === "running") {
    Icon = Loader2
    tone = "bg-emerald-500"
  } else if (state.kind === "background") {
    Icon = Hourglass
    tone = "bg-muted-foreground"
  } else if (state.kind === "waiting") {
    Icon = Clock
    tone = "bg-muted-foreground"
  } else {
    Icon = X
    tone = state.kind === "stopped" ? "bg-muted-foreground" : "bg-destructive"
  }
  return (
    <span
      aria-hidden
      className={cn(
        "absolute -end-0.5 -bottom-0.5 flex size-3.5 items-center justify-center rounded-full text-white ring-[1.5px] ring-background",
        tone
      )}
    >
      <Icon
        className={cn(
          "size-[0.5625rem] stroke-[2.8]",
          state.kind === "running" && "animate-spin"
        )}
      />
    </span>
  )
}

/** The row's folder, as its second line names it: a worktree under its
 *  repository's name (its branch says which), a folder under its alias. */
function folderLabelOf(
  folder: Pick<FolderDetail, "name" | "alias" | "parent_id"> | undefined,
  allFolders: readonly FolderDetail[]
): string | null {
  if (!folder) return null
  const root =
    folder.parent_id != null
      ? (allFolders.find((f) => f.id === folder.parent_id) ?? folder)
      : folder
  return root.alias?.trim() || root.name
}

/** The branch a row names: the conversation's, unless it is the one its
 *  repository is on — the usual case, which says nothing. */
function branchWorthNaming(
  branch: string | null,
  folder: FolderDetail | undefined,
  allFolders: readonly FolderDetail[]
): string | null {
  if (!branch) return null
  const root =
    folder?.parent_id != null
      ? allFolders.find((f) => f.id === folder.parent_id)
      : folder
  return root?.git_branch === branch ? null : branch
}

function RowTime({
  row,
  state,
}: {
  row: ConversationRowData
  state: RowState
}) {
  const locale = useLocale()
  // The one shared clock: no timer of its own per row.
  const now = useSharedNow()
  if (state.kind === "running") {
    if (state.since == null) return null
    return (
      <span className="shrink-0 text-xs font-semibold tabular-nums text-emerald-600 dark:text-emerald-500">
        {formatRowDuration(now - state.since, locale)}
      </span>
    )
  }
  if (state.kind === "waiting") {
    return (
      <span className="shrink-0 text-xs text-muted-foreground tabular-nums">
        {resetClock(state.until, now, locale)}
      </span>
    )
  }
  if (row.at == null) return null
  return (
    <span
      className={cn(
        "shrink-0 text-xs tabular-nums",
        state.kind === "needs"
          ? "font-semibold text-amber-600 dark:text-amber-500"
          : row.unread && state.kind !== "background"
            ? "font-semibold text-primary"
            : "text-muted-foreground"
      )}
    >
      {formatRowTime(row.at, now, locale)}
    </span>
  )
}

function StatePill({ state }: { state: RowState }) {
  const t = useTranslations("Mobile.row")
  const tStatus = useTranslations("Folder.statusLabels")
  if (state.kind === "needs") {
    return (
      <span className="shrink-0 rounded-4xl bg-amber-500/15 px-1.5 text-[0.71875rem] leading-4 font-semibold text-amber-700 dark:text-amber-400">
        {t(`needs.${state.block}`)}
      </span>
    )
  }
  if (state.kind === "waiting" || state.kind === "background") {
    return (
      <span className="shrink-0 rounded-4xl bg-muted px-1.5 text-[0.71875rem] leading-4 font-semibold text-muted-foreground">
        {t(state.kind)}
      </span>
    )
  }
  if (state.kind === "running" || state.kind === "idle") return null
  return (
    <span
      className={cn(
        "shrink-0 rounded-4xl px-1.5 text-[0.71875rem] leading-4 font-semibold",
        state.kind === "stopped"
          ? "bg-muted text-muted-foreground"
          : "bg-destructive/12 text-destructive"
      )}
    >
      {tStatus(state.kind === "stopped" ? "cancelled" : state.kind)}
    </span>
  )
}

interface MobileConversationRowProps {
  row: ConversationRowData
  onOpen: (row: ConversationRowData) => void
  onMenu?: (row: ConversationRowData) => void
  /** Its conversation is open beside the list (a wide screen). */
  selected?: boolean
  /** It is stopped until then and goes on by itself. */
  waitsUntil?: string | null
}

function sameRowState(a: RowState, b: RowState): boolean {
  if (a.kind !== b.kind) return false
  if (a.kind === "needs") {
    const other = b as typeof a
    return a.block === other.block && a.since === other.since
  }
  if (a.kind === "running") return a.since === (b as typeof a).since
  return true
}

/** The same row, field by field (every field of `ConversationRowData`): the
 *  list builds its rows afresh each time the inbox or the conversations
 *  change, though most of them say the same. */
function sameRow(a: ConversationRowData, b: ConversationRowData): boolean {
  return (
    a === b ||
    (a.id === b.id &&
      a.folderId === b.folderId &&
      a.agentType === b.agentType &&
      a.title === b.title &&
      a.isChat === b.isChat &&
      a.branch === b.branch &&
      sameRowState(a.state, b.state) &&
      a.unread === b.unread &&
      a.at === b.at &&
      a.turnEndedAt === b.turnEndedAt &&
      a.pinned === b.pinned &&
      a.completed === b.completed)
  )
}

/**
 * A conversation in a phone list, in two lines: its title and when it last
 * moved; where it is (folder · branch — or, in a project's own list,
 * branch · agent) with what it waits on. Its state is in the avatar's badge,
 * the time's colour and the small pill; an unseen end is a bold title and a
 * dot. A tap opens it, a long press (or a right click) asks for its menu.
 *
 * Rendered again only when what it shows changes (`sameRow`), its time
 * aside, which renews itself; the list's callbacks must be stable.
 */
export const MobileConversationRow = memo(
  MobileConversationRowImpl,
  (prev, next) =>
    sameRow(prev.row, next.row) &&
    prev.onOpen === next.onOpen &&
    prev.onMenu === next.onMenu &&
    prev.selected === next.selected &&
    prev.waitsUntil === next.waitsUntil
)

function MobileConversationRowImpl({
  row,
  onOpen,
  onMenu,
  selected = false,
  waitsUntil = null,
}: MobileConversationRowProps) {
  const t = useTranslations("Mobile")
  // What ran when the connection was last up may have ended since: until the
  // computer says so again, the row neither spins nor counts — it shows when
  // it was last used.
  const live = useInboxStore((s) => s.live)
  const until = parseTime(waitsUntil)
  const state: RowState =
    row.state.kind !== "running" && row.state.kind !== "background"
      ? row.state
      : !live
        ? { kind: "idle" }
        : until !== null
          ? { kind: "waiting", until }
          : row.state
  const folder = useAppWorkspaceStore((s) =>
    s.allFolders.find((f) => f.id === row.folderId)
  )
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const longPress = useLongPressToOpenMenu({ enabled: onMenu != null })
  // The press that opened the menu must not open the conversation too.
  const menuOpened = useRef(false)

  const title =
    formatConversationTitle(row.title) || t("conversations.untitled")
  const branch = branchWorthNaming(row.branch, folder, allFolders)
  const showDot =
    row.unread &&
    state.kind !== "needs" &&
    state.kind !== "running" &&
    state.kind !== "background" &&
    state.kind !== "waiting"

  let where
  if (row.isChat) {
    where = (
      <span className="flex min-w-0 items-center gap-1 truncate text-muted-foreground">
        <MessageCircle className="size-3 shrink-0" aria-hidden />
        <span className="truncate">{t("conversation.chat")}</span>
      </span>
    )
  } else {
    const color = normalizeFolderThemeColor(folder?.color)
    const tint = folderTitleTintVars(color)
    where = (
      <span className="flex min-w-0 items-center gap-1 text-muted-foreground">
        <Folder
          aria-hidden
          style={tint}
          className={cn("size-3 shrink-0", tint && "folder-title-tint")}
        />
        <span className="truncate">
          {folderLabelOf(folder, allFolders) ?? "—"}
        </span>
        {branch ? (
          <span className="min-w-0 truncate text-muted-foreground/70">
            · {branch}
          </span>
        ) : null}
      </span>
    )
  }

  return (
    <li className="group">
      <button
        type="button"
        aria-current={selected ? "page" : undefined}
        {...longPress}
        onContextMenu={(event) => {
          if (!onMenu) return
          event.preventDefault()
          menuOpened.current = true
          onMenu(row)
        }}
        onClick={() => {
          if (menuOpened.current) {
            menuOpened.current = false
            return
          }
          onOpen(row)
        }}
        onPointerDown={(event) => {
          menuOpened.current = false
          longPress.onPointerDown(event)
        }}
        // The tab's gutter (`mobile-metrics`, as its title and headings) on
        // both sides: the avatar under the title's first letter, the time
        // and the pill on the headings' end.
        className={cn(
          "group/row relative flex w-full items-center gap-3 px-4 py-2.5 text-start select-none [-webkit-touch-callout:none] active:bg-muted/70",
          selected ? "bg-muted" : "hover:bg-muted/50"
        )}
      >
        {/* A muted tile on the page; on a tinted row (hovered, pressed,
            open beside the list) the tile would melt into the tint, so it
            turns to the page's colour with a hairline edge. */}
        <span
          className={cn(
            "relative flex size-9 shrink-0 items-center justify-center rounded-lg transition-colors",
            selected
              ? "bg-background ring-1 ring-border/70"
              : "bg-muted group-hover/row:bg-background group-hover/row:ring-1 group-hover/row:ring-border/70 group-active/row:bg-background group-active/row:ring-1 group-active/row:ring-border/70"
          )}
        >
          <AgentIcon agentType={row.agentType} className="size-5" />
          <StateBadge state={state} />
        </span>
        {/* The two lines' letters level with the avatar: the title's tops
            on its top edge, the second line's baseline on its bottom. Each
            line keeps some 3.6px over its letters' tops and under its
            baseline, so the pair is that much taller than the avatar and
            reaches past it by as much (and takes no more room for it). */}
        <span className="-my-[0.225rem] flex h-[2.7rem] min-w-0 flex-1 flex-col justify-between">
          <span className="flex items-center gap-2 leading-[1.125rem]">
            <span
              className={cn(
                "min-w-0 flex-1 truncate text-[0.96875rem]",
                row.unread ? "font-semibold" : "font-medium"
              )}
            >
              {title}
            </span>
            <RowTime row={row} state={state} />
          </span>
          <span className="flex min-w-0 items-center gap-1.5 text-[0.78125rem] leading-4">
            <span className="min-w-0 flex-1">{where}</span>
            <StatePill state={state} />
            {showDot ? (
              <span className="flex shrink-0 items-center">
                <span aria-hidden className="size-2 rounded-full bg-primary" />
                <span className="sr-only">{t("conversations.unread")}</span>
              </span>
            ) : null}
          </span>
        </span>
        <span
          aria-hidden
          // From the text's start: the gutter, the avatar, the gap.
          className="absolute start-16 end-0 bottom-0 h-px bg-border/50 group-last:hidden"
        />
      </button>
    </li>
  )
}
