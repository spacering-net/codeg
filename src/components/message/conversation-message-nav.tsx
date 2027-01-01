"use client"

import {
  memo,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from "react"
import {
  ArrowDown,
  ArrowUp,
  ArrowUpRightIcon,
  BotIcon,
  ChevronDown,
  FileMinus2,
  FilePen,
  FilePlus2,
  FileTextIcon,
  Loader2,
  Maximize2,
  RotateCcw,
  RotateCw,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { Virtualizer, type VirtualizerHandle } from "virtua"

import {
  OpenNavSubAgentContext,
  type NavSubAgent as OpenedSubAgent,
} from "@/components/conversations/ask-panel-slot"
import { CompactDiff } from "@/components/diff/compact-diff"
import { ViewModeToggle } from "@/components/diff/view-mode-toggle"
import { RailIcon } from "@/components/message/activity/rail-icon"
import {
  DelegationIdentityGlyph,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import {
  DelegationStatusWord,
  delegationStepStatus,
} from "@/components/message/delegation-status-badge"
import {
  CollabStatusWord,
  collabStepStatus,
} from "@/components/message/collab-status-word"
import { MessageNavScrollContext } from "@/components/message/message-nav-scroll-context"
import { NameDot } from "@/components/message/name-dot"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { useActiveFolder } from "@/contexts/active-folder-context"
import { useCollabIdentity } from "@/components/message/use-collab-identity"
import { useCollabAgentLive } from "@/hooks/use-collab-agent-live"
import { useCollabSelect } from "@/hooks/use-collab-tree"
import {
  useDelegationCardModel,
  type DelegationCardSource,
  type DelegationIdentity,
} from "@/hooks/use-delegation-card-model"
import { useMinuteNow } from "@/hooks/use-minute-now"
import { useOpenFileTarget } from "@/hooks/use-open-file-target"
import type { DiffViewMode } from "@/lib/diff-view-mode-prefs"
import { formatTimeAgo } from "@/lib/relative-time"
import { formatRelative } from "@/components/conversations/sidebar-conversation-grouping"
import {
  fileNameOf,
  isAddedFileDiff,
  isRemovedFileDiff,
  normalizeSlashPath,
  toFolderRelativePath,
} from "@/lib/file-path-display"
import { useSessionDetailsDiffView } from "@/lib/session-details-prefs"
import type { FileChangeStat } from "@/lib/session-files"
import { agentOfCall } from "@/lib/agent-tools"
import type { StepStatus } from "@/lib/activity/types"
import {
  isStartedAgent,
  type StartedAgentSource,
  type SubAgentSource,
} from "@/lib/sub-agent-source"
import { cn } from "@/lib/utils"

/** One navigable user message. Present for every user turn, even when it made
 *  no file edits (`hasChanges === false`) so the list is a complete index —
 *  including the messages above the loaded window of a long conversation. */
export interface MessageNavEntry {
  /** Index into the rendered `threadItems` array — fed to `scrollToIndex`.
   *  Null for a message above the loaded window. */
  threadIndex: number | null
  /** Global turn index of a message above the loaded window (what paging it
   *  in needs); null for a loaded one. */
  turnIndex: number | null
  turnId: string
  /** 1-based position among the conversation's user messages. */
  ordinal: number
  /** When the message was sent (epoch ms), if its turn says. */
  sentAt?: number | null
  label: string
  additions: number
  deletions: number
  /** The files the message's round changed, one per file. */
  files: readonly FileChangeStat[]
  /** The sub-agents its round started or brought back, in order. */
  subAgents: readonly SubAgentSource[]
  hasChanges: boolean
}

interface MessageNavListProps {
  /** Per-message rows, in conversation order. */
  entries: readonly MessageNavEntry[]
  /** Jump to a message: the transcript scrolls to a loaded one, or pages one
   *  above the loaded window in first. */
  onSelect: (entry: MessageNavEntry) => void
  /** The message being paged in for a jump, if any. */
  revealingTurnId?: string | null
  /** The message the transcript is showing, highlighted. */
  currentTurnId?: string | null
  /** The round the agent is on: its message is listed first while it runs,
   *  and goes back to its place once it is done. */
  running?: { turnId: string } | null
  /** The messages above the loaded window aren't listed yet: their outline
   *  is loading, or failed to (offering `onRetryEarlier`). */
  earlier?: "loading" | "error" | null
  onRetryEarlier?: () => void
}

/** A collapsed row with the gap under it — what an unmeasured row is assumed
 *  to take. */
const ROW_SIZE = 33

/** The height of the navigator's sticky section header, which covers the top
 *  of the scroll area: a row under it is out of view. */
const STICKY_HEADER_PX = 36

const NO_OPEN_DIFFS: Readonly<Record<string, boolean>> = {}

function hasDetails(entry: MessageNavEntry): boolean {
  return entry.subAgents.length > 0 || entry.files.length > 0
}

/**
 * The message navigator of a conversation, shown in the Session Details side
 * panel: one row per user message, in order, its number in a pill down the
 * left. Clicking a message jumps the transcript to it and opens it onto a
 * band of what its round did, drawn the way the transcript's activity draws
 * it: a line per sub-agent — its logo in a status ring, how it is doing in
 * words — which opens the sub-agent's conversation, then the files it
 * changed, a line each, whose diff unfolds under the line in a panel
 * (inline or side by side) and whose name opens the file in the workspace's
 * file tabs. One message is open at a time: the latest, until another is
 * clicked or its chevron opens or closes one — which neither jumps the
 * transcript nor leaves another open. While the agent is answering a message, that message heads the
 * list, its number in the accent colour, so what is under way is the first
 * thing in view; its row says what its round has done so far, as any other's.
 *
 * Its fills are tints, never the opaque page colour, so a workspace
 * background image shows through them as through the transcript's, and its
 * hairlines are the transcript's (`ws-msg-scope`).
 *
 * A long conversation loads its messages a window at a time; the list still
 * covers all of them, and a message above the window is paged in when it is
 * clicked (`onSelect`). Inside the Session Details tab only the rows in view
 * are rendered (`MessageNavScrollContext`), and those are memoized on their
 * entry, which the insights store keeps by identity while it is unchanged —
 * so a streaming reply that changes no row re-renders none of them.
 *
 * Its open message and diffs belong to one conversation: a host showing
 * another one remounts the list (turn ids repeat across conversations).
 */
export const MessageNavList = memo(function MessageNavList({
  entries,
  onSelect,
  revealingTurnId = null,
  currentTurnId = null,
  running = null,
  earlier = null,
  onRetryEarlier,
}: MessageNavListProps) {
  const t = useTranslations("Folder.chat.messageNav")
  const { activeFolder: folder } = useActiveFolder()
  const openFileTarget = useOpenFileTarget()
  const [view, setView] = useSessionDetailsDiffView()
  const scrollElement = useContext(MessageNavScrollContext)

  // The message showing its sub-agents and files: the one last clicked, or —
  // until one is — the latest. `{ turnId: null }` is "closed by hand".
  const [chosen, setChosen] = useState<{ turnId: string | null } | null>(null)
  const lastTurnId = entries[entries.length - 1]?.turnId ?? null
  // The message being answered — the last one, as a rule — and the rest,
  // listed under it while it runs.
  const runningTurnId = running?.turnId ?? null
  const runningEntry = useMemo(() => {
    if (runningTurnId == null) return null
    const last = entries[entries.length - 1]
    return last?.turnId === runningTurnId
      ? last
      : (entries.find((entry) => entry.turnId === runningTurnId) ?? null)
  }, [entries, runningTurnId])
  const listed = useMemo(
    () =>
      runningEntry
        ? entries.filter((entry) => entry !== runningEntry)
        : entries,
    [entries, runningEntry]
  )
  const openTurnId = chosen ? chosen.turnId : lastTurnId
  const runningOpen =
    runningEntry != null &&
    runningEntry.turnId === openTurnId &&
    hasDetails(runningEntry)
  // The running message's place above the rows, for the button that brings
  // the current message back when that is the one.
  const pinnedRef = useRef<HTMLDivElement>(null)
  // Which files show their diff, by file id (unique to a conversation). Held
  // here, not in a row: a row scrolled out of view is unmounted.
  const [openDiffs, setOpenDiffs] = useState<Record<string, boolean>>({})

  const select = useCallback(
    (entry: MessageNavEntry) => {
      setChosen((prev) =>
        prev?.turnId === entry.turnId ? prev : { turnId: entry.turnId }
      )
      onSelect(entry)
    },
    [onSelect]
  )
  // The row's chevron: opens or closes its message without jumping to it.
  const toggleOpen = useCallback((entry: MessageNavEntry, open: boolean) => {
    setChosen(open ? { turnId: null } : { turnId: entry.turnId })
  }, [])
  const toggleDiff = useCallback((fileId: string) => {
    setOpenDiffs((prev) => ({ ...prev, [fileId]: !prev[fileId] }))
  }, [])
  const openFile = useCallback(
    (path: string) => {
      // Absolute or relative to the active folder, as the agent reported it —
      // the opener takes both.
      void openFileTarget(normalizeSlashPath(path))
    },
    [openFileTarget]
  )
  const openDiffInTab = useCallback(
    (file: FileChangeStat, groupLabel: string) => {
      if (!file.diff) return
      void openFileTarget(file.path, {
        diff: { content: file.diff, groupLabel },
      })
    },
    [openFileTarget]
  )

  // Called for the rows on screen only, when the list is virtualized: the
  // list re-renders whenever the transcript's current message moves.
  const renderRow = (entry: MessageNavEntry) => {
    const open = entry.turnId === openTurnId && hasDetails(entry)
    const isRunning = entry === runningEntry
    return (
      <MessageNavRow
        key={entry.turnId}
        entry={entry}
        open={open}
        running={isRunning}
        current={entry.turnId === currentTurnId}
        revealing={entry.turnId === revealingTurnId}
        folderPath={folder?.path}
        openDiffs={open ? openDiffs : NO_OPEN_DIFFS}
        view={view}
        onSelect={select}
        onToggleOpen={toggleOpen}
        onToggleDiff={toggleDiff}
        onOpenFile={openFile}
        onOpenDiffInTab={openDiffInTab}
        onSwitchView={setView}
      />
    )
  }

  return (
    <div className="ws-msg-scope min-w-0">
      {earlier === "loading" && (
        <div className="flex h-8 min-w-0 items-center gap-2 text-2xs text-muted-foreground">
          <span className="flex w-5 shrink-0 justify-center">
            <span aria-hidden="true" className="inline-flex animate-spin">
              <Loader2 className="size-3" />
            </span>
          </span>
          <span className="min-w-0 truncate">{t("loadingEarlier")}</span>
        </div>
      )}
      {earlier === "error" && (
        <button
          type="button"
          onClick={onRetryEarlier}
          className="flex h-8 w-full min-w-0 items-center gap-2 rounded-lg text-start text-2xs text-muted-foreground outline-none transition-colors hover:text-primary focus-visible:ring-[3px] focus-visible:ring-ring/50"
        >
          <span className="flex w-5 shrink-0 justify-center">
            <RotateCw aria-hidden="true" className="size-3" />
          </span>
          <span className="min-w-0 truncate">{t("loadEarlier")}</span>
        </button>
      )}
      {runningEntry && (
        // Set apart from the messages before it by a hairline — its own
        // when it is open, whose round already ends in one: two would
        // stack.
        <div
          ref={pinnedRef}
          data-testid="nav-running"
          className={cn(
            listed.length > 0 &&
              !runningOpen &&
              "mb-1 border-b border-border/60 pb-1"
          )}
        >
          {renderRow(runningEntry)}
        </div>
      )}
      {scrollElement ? (
        <VirtualRows
          scrollElement={scrollElement}
          entries={listed}
          pinnedEntry={runningEntry}
          pinnedRef={pinnedRef}
          currentTurnId={currentTurnId}
          openTurnId={openTurnId}
          renderRow={renderRow}
        />
      ) : (
        <ol>
          {listed.map((entry) => (
            <li key={entry.turnId}>{renderRow(entry)}</li>
          ))}
        </ol>
      )}
    </div>
  )
})

/**
 * The offset of `list` from the top of what `scrollElement` scrolls: where
 * the virtualized rows start. Remeasured whenever anything above them changes
 * size (the plan folding, the summary card wrapping), which resizes the
 * scrolled content around them.
 */
function useStartMargin(
  scrollElement: HTMLElement,
  list: RefObject<HTMLElement | null>
): number {
  const [margin, setMargin] = useState(0)
  useLayoutEffect(() => {
    const element = list.current
    if (!element) return
    const measure = () => {
      const offset =
        element.getBoundingClientRect().top -
        scrollElement.getBoundingClientRect().top +
        scrollElement.scrollTop
      setMargin((prev) => (Math.abs(prev - offset) < 0.5 ? prev : offset))
    }
    measure()
    // The scrolled content holding the list: its size changes with anything
    // above the list.
    let content: HTMLElement = element
    while (content.parentElement && content.parentElement !== scrollElement) {
      content = content.parentElement
    }
    const observer = new ResizeObserver(measure)
    observer.observe(content)
    return () => observer.disconnect()
  }, [scrollElement, list])
  return margin
}

/**
 * The rows, rendered only around what the scroll area shows, and — when the
 * transcript's current message is out of view — a button at the bottom of
 * the panel that brings it back. The current message may be the running one,
 * listed apart above the rows (`pinnedEntry`, drawn in `pinnedRef`).
 */
function VirtualRows({
  scrollElement,
  entries,
  pinnedEntry,
  pinnedRef,
  currentTurnId,
  openTurnId,
  renderRow,
}: {
  scrollElement: HTMLElement
  entries: readonly MessageNavEntry[]
  pinnedEntry: MessageNavEntry | null
  pinnedRef: RefObject<HTMLElement | null>
  currentTurnId: string | null
  /** The open message: opening one and closing another can move the
   *  current message without changing how tall the list is. */
  openTurnId: string | null
  renderRow: (entry: MessageNavEntry) => ReactElement
}) {
  const t = useTranslations("Folder.chat.messageNav")
  const listRef = useRef<HTMLDivElement>(null)
  const handleRef = useRef<VirtualizerHandle>(null)
  const scrollRef = useMemo(() => ({ current: scrollElement }), [scrollElement])
  const startMargin = useStartMargin(scrollElement, listRef)
  const currentPinned =
    pinnedEntry != null && pinnedEntry.turnId === currentTurnId
  const currentIndex = useMemo(
    () =>
      currentPinned
        ? -1
        : entries.findIndex((entry) => entry.turnId === currentTurnId),
    [entries, currentTurnId, currentPinned]
  )

  // The current message's span in the scrolled content, or null when there
  // is none (or it isn't laid out).
  const locate = useCallback((): { top: number; size: number } | null => {
    if (currentPinned) {
      const element = pinnedRef.current
      if (!element) return null
      const rect = element.getBoundingClientRect()
      return {
        top:
          rect.top -
          scrollElement.getBoundingClientRect().top +
          scrollElement.scrollTop,
        size: rect.height,
      }
    }
    const handle = handleRef.current
    if (!handle || currentIndex < 0) return null
    return {
      top: startMargin + handle.getItemOffset(currentIndex),
      size: handle.getItemSize(currentIndex),
    }
  }, [currentPinned, pinnedRef, scrollElement, startMargin, currentIndex])

  // Where the current message is relative to the view: null while it is in
  // view (or there is none).
  const [away, setAway] = useState<"above" | "below" | null>(null)
  useEffect(() => {
    let frame = 0
    const check = () => {
      const span = locate()
      if (!span) {
        setAway(null)
        return
      }
      const top = span.top
      const bottom = top + span.size
      const viewTop = scrollElement.scrollTop + STICKY_HEADER_PX
      const viewBottom = scrollElement.scrollTop + scrollElement.clientHeight
      setAway(bottom <= viewTop ? "above" : top >= viewBottom ? "below" : null)
    }
    // After layout: the rows are measured by then.
    const schedule = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(check)
    }
    schedule()
    scrollElement.addEventListener("scroll", check, { passive: true })
    // What is in view also changes without a scroll: the panel resizing, a
    // row growing or shrinking (a message opening, a diff folding) — and the
    // open message changing (`openTurnId`), which can move the current one
    // while the list keeps its height, so nothing is resized.
    const observer = new ResizeObserver(schedule)
    observer.observe(scrollElement)
    if (listRef.current) observer.observe(listRef.current)
    if (currentPinned && pinnedRef.current) observer.observe(pinnedRef.current)
    return () => {
      cancelAnimationFrame(frame)
      observer.disconnect()
      scrollElement.removeEventListener("scroll", check)
    }
  }, [scrollElement, locate, currentPinned, pinnedRef, entries, openTurnId])

  // Centre the current message in the scroll area. The scroll element is
  // scrolled directly rather than through the virtualizer's `scrollToIndex`,
  // which leaves an outside scroll container where it was; the rows on the
  // way are rendered as it scrolls.
  const scrollToCurrent = () => {
    const span = locate()
    if (!span) return
    scrollElement.scrollTo({
      top: Math.max(0, span.top - (scrollElement.clientHeight - span.size) / 2),
      behavior: "smooth",
    })
  }

  const current = currentPinned
    ? pinnedEntry
    : currentIndex >= 0
      ? entries[currentIndex]
      : null
  return (
    <>
      <div ref={listRef}>
        <Virtualizer
          ref={handleRef}
          scrollRef={scrollRef}
          startMargin={startMargin}
          itemSize={ROW_SIZE}
          as="ol"
          item="li"
          data={entries}
        >
          {renderRow}
        </Virtualizer>
      </div>
      {away && current && (
        // Zero height, stuck to the bottom of the scroll area while the list
        // runs past it. Over a background image the fade into the page colour
        // would be an opaque band (`ws-no-fade` drops it), and the button
        // frosts over the rows instead (`ws-msg-card` + blur).
        <div className="pointer-events-none sticky bottom-0 z-10 h-0">
          <div className="ws-no-fade absolute inset-x-0 bottom-0 flex h-14 items-end justify-center bg-gradient-to-t from-background via-background/80 to-transparent pb-3">
            <button
              type="button"
              onClick={scrollToCurrent}
              aria-label={t("scrollToCurrent", { ordinal: current.ordinal })}
              className="ws-msg-card pointer-events-auto flex h-7 items-center gap-1.5 rounded-4xl border border-border bg-background ps-2.5 pe-3 text-xs shadow-md outline-none backdrop-blur-md transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/50"
            >
              {away === "below" ? (
                <ArrowDown
                  aria-hidden="true"
                  className="size-3.5 text-muted-foreground"
                />
              ) : (
                <ArrowUp
                  aria-hidden="true"
                  className="size-3.5 text-muted-foreground"
                />
              )}
              {t("currentMessage")}
              <span className="text-2xs text-muted-foreground tabular-nums">
                #{current.ordinal}
              </span>
            </button>
          </div>
        </div>
      )}
    </>
  )
}

/**
 * A message's number, in a disc as wide as the left column — a capsule for
 * more digits — so the titles beside them line up with each other and with
 * the section header's above them, the disc's edge on the panel's hairlines'
 * start. Its side padding stays narrow for that: two digits still fit the
 * column; three widen it, and only that row's title moves over. A faint
 * tint of the ink, solid for the message the transcript is showing, a tint of
 * the accent (the theme colour) for the one being answered. A row's hover turns it the colour its text turns;
 * the row takes no fill.
 */
function NumberPill({
  ordinal,
  current,
  revealing,
  running = false,
}: {
  ordinal: number
  current: boolean
  revealing: boolean
  running?: boolean
}) {
  return (
    <span className="flex min-w-5 shrink-0 justify-center">
      <span
        className={cn(
          "flex size-5 min-w-fit items-center justify-center rounded-4xl px-1 text-2xs tabular-nums transition-colors",
          running
            ? "bg-primary/15 font-semibold text-primary"
            : current
              ? "bg-primary font-semibold text-primary-foreground"
              : "bg-foreground/[0.06] font-medium text-muted-foreground group-hover/navrow:bg-primary/10 group-hover/navrow:text-primary"
        )}
      >
        {revealing ? (
          <span aria-hidden="true" className="inline-flex animate-spin">
            <Loader2 className="size-3" />
          </span>
        ) : (
          ordinal
        )}
      </span>
    </span>
  )
}

/**
 * A message's row end: what its round did — how many sub-agents it started
 * and files it changed — the same whether the message is open or not, and
 * whether it is pointed at or not, so nothing at the row's end shifts. The
 * counts are read out in words.
 */
function RowEnd({
  agentCount,
  fileCount,
}: {
  agentCount: number
  fileCount: number
}) {
  const t = useTranslations("Folder.chat.messageNav")
  if (agentCount === 0 && fileCount === 0) return null
  return (
    <span className="flex h-5 shrink-0 items-center gap-2 text-2xs text-muted-foreground tabular-nums">
      {agentCount > 0 && (
        <span className="flex items-center gap-0.5">
          <BotIcon aria-hidden="true" className="size-3" />
          <span aria-hidden="true">{agentCount}</span>
          <span className="sr-only">
            {t("subAgentCount", { count: agentCount })}
          </span>
        </span>
      )}
      {fileCount > 0 && (
        <span className="flex items-center gap-0.5">
          <FileTextIcon aria-hidden="true" className="size-3" />
          <span aria-hidden="true">{fileCount}</span>
          <span className="sr-only">
            {t("fileCount", { count: fileCount })}
          </span>
        </span>
      )}
    </span>
  )
}

/** When a message was sent, as "6 minutes ago", the date and time in its
 *  tooltip. */
function SentAgo({ at }: { at: number }) {
  const locale = useLocale()
  const now = useMinuteNow()
  return (
    <time
      dateTime={new Date(at).toISOString()}
      title={new Date(at).toLocaleString(locale)}
    >
      {formatTimeAgo(at, now, locale)}
    </time>
  )
}

/** When a message was sent, short — "5m", "2h", "3d" — as the conversation
 *  list's rows say it; the date and time in its tooltip. */
function SentShort({ at }: { at: number }) {
  const locale = useLocale()
  const now = useMinuteNow()
  const iso = new Date(at).toISOString()
  return (
    <time dateTime={iso} title={new Date(at).toLocaleString(locale)}>
      {formatRelative(iso, now)}
    </time>
  )
}

/** Added and removed line counts, a zero left out, as one left-to-right unit:
 *  an RTL row would otherwise put each sign behind its number. */
function DiffStats({
  additions,
  deletions,
  className,
}: {
  additions: number
  deletions: number
  className?: string
}) {
  if (additions === 0 && deletions === 0) return null
  return (
    <span
      dir="ltr"
      className={cn(
        "flex shrink-0 gap-1 font-mono text-2xs tabular-nums",
        className
      )}
    >
      {additions > 0 && <span className="text-tone-success">+{additions}</span>}
      {deletions > 0 && <span className="text-tone-danger">−{deletions}</span>}
    </span>
  )
}

/**
 * One kind of thing an open message's round did — its sub-agents, its files —
 * under a hairline: a heading with the kind's icon in the number column and
 * its count beside it (and, for files, their line counts where each file's
 * own end), then a line each.
 */
function NavGroup({
  icon,
  label,
  aside,
  children,
}: {
  icon: ReactElement
  label: string
  aside?: ReactElement | null
  children: ReactElement[]
}) {
  return (
    <div className="mt-1 border-t border-border/50 pt-1">
      <div className="flex h-6 min-w-0 items-center gap-2 text-2xs text-muted-foreground">
        <span aria-hidden="true" className="flex w-5 shrink-0 justify-center">
          {icon}
        </span>
        <span className="min-w-0 truncate font-medium">{label}</span>
        {/* Ends where a file line's counts do, before its chevron
            (`gap-2` + `size-5`). */}
        {aside ? <span className="ms-auto me-7 flex">{aside}</span> : null}
      </div>
      {children}
    </div>
  )
}

const MessageNavRow = memo(function MessageNavRow({
  entry,
  open,
  current,
  revealing,
  running,
  folderPath,
  openDiffs,
  view,
  onSelect,
  onToggleOpen,
  onToggleDiff,
  onOpenFile,
  onOpenDiffInTab,
  onSwitchView,
}: {
  entry: MessageNavEntry
  open: boolean
  current: boolean
  revealing: boolean
  /** The agent is answering this message now. */
  running: boolean
  folderPath: string | undefined
  openDiffs: Readonly<Record<string, boolean>>
  view: DiffViewMode
  onSelect: (entry: MessageNavEntry) => void
  onToggleOpen: (entry: MessageNavEntry, open: boolean) => void
  onToggleDiff: (fileId: string) => void
  onOpenFile: (path: string) => void
  onOpenDiffInTab: (file: FileChangeStat, groupLabel: string) => void
  onSwitchView: (view: DiffViewMode) => void
}) {
  const t = useTranslations("Folder.chat.messageNav")
  const agentCount = entry.subAgents.length
  const fileCount = entry.files.length
  const expandable = agentCount > 0 || fileCount > 0

  const locale = useLocale()
  // The message's text, which tells one row's chevron from another's.
  const labelId = useId()
  const sentAt = entry.sentAt ?? null
  // The whole message on hover, and when it was sent.
  const tooltip =
    sentAt != null
      ? `${entry.label}\n${new Date(sentAt).toLocaleString(locale)}`
      : entry.label

  // The row's head is the same open or closed — the number, the title's first
  // line and the row's end stay where they are, the chevron only turns — so
  // opening a message only adds to it: the rest of its title, when it was
  // sent, and its round under it.
  const head = (
    <div className="flex min-w-0 items-start gap-1">
      <button
        type="button"
        data-testid="nav-message"
        onClick={() => onSelect(entry)}
        aria-current={current ? "location" : undefined}
        aria-busy={revealing || undefined}
        title={tooltip}
        // No fill, for the message the transcript shows either: its
        // number's solid disc and its heavier text mark it, and hovering
        // one only turns its number and text the accent colour.
        className="group/navrow flex min-w-0 flex-1 items-start gap-2 rounded-lg py-1.5 text-start outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
      >
        <NumberPill
          ordinal={entry.ordinal}
          current={current}
          revealing={revealing}
          running={running}
        />
        <span className="min-w-0 flex-1">
          <span
            id={labelId}
            className={cn(
              "block text-[0.8125rem] leading-5 transition-colors group-hover/navrow:text-primary",
              open ? "line-clamp-3 [overflow-wrap:anywhere]" : "truncate",
              current || running
                ? "font-medium text-foreground"
                : open
                  ? "text-foreground"
                  : "text-foreground/85"
            )}
          >
            {entry.label}
          </span>
          {open && sentAt != null && (
            <span
              data-testid="nav-row-time"
              className="mt-0.5 block text-2xs leading-4 text-muted-foreground"
            >
              <SentAgo at={sentAt} />
            </span>
          )}
        </span>
        {expandable ? (
          <RowEnd agentCount={agentCount} fileCount={fileCount} />
        ) : sentAt != null ? (
          // Nothing to sum up or open: when it was sent, at the row's end,
          // where the chevrons end.
          <span
            data-testid="nav-row-sent"
            className="flex h-5 shrink-0 items-center text-2xs text-muted-foreground tabular-nums"
          >
            <SentShort at={sentAt} />
          </span>
        ) : null}
      </button>
      {expandable && (
        <button
          type="button"
          data-testid="nav-message-toggle"
          onClick={() => onToggleOpen(entry, open)}
          aria-expanded={open}
          aria-label={open ? t("collapse") : t("expand")}
          aria-describedby={labelId}
          title={open ? t("collapse") : t("expand")}
          className={cn(DISCLOSURE, "mt-1.5")}
        >
          {/* Points along the line while closed, at the end it sits at;
              open, down at what it shows — as a section header's does. */}
          <ChevronDown
            aria-hidden="true"
            className={cn(
              "size-3.5 motion-safe:transition-transform",
              !open && "-rotate-90 rtl:rotate-90"
            )}
          />
        </button>
      )}
    </div>
  )

  if (!open) {
    return (
      // The gap under a row is padding, not margin: the virtualizer measures
      // the row's box. `text-start`, as on an open row: see there.
      <div className="pb-px text-start">{head}</div>
    )
  }

  return (
    // `text-start`: a list item's own `text-align` (`-webkit-match-parent`)
    // turns the list's logical start into a physical right under RTL, which
    // would carry through a diff's `dir="ltr"` and push its code against the
    // panel's right edge. No padding over the head that a closed row lacks,
    // so the head doesn't move as the row opens.
    <div className="pb-px text-start">
      {head}
      {/* Its round, straight on the panel like the rest of it: a group per
          kind of thing it did, every icon in the number column and every
          text on the message's; a hairline closes the round off from the
          messages after it. Fading in, so what opens reads as unfolding. */}
      <div className="mb-1 border-b border-border/50 pb-1.5 motion-safe:animate-in motion-safe:fade-in-0 motion-safe:duration-200">
        {agentCount > 0 && (
          <NavGroup
            icon={<BotIcon className="size-3.5" />}
            label={t("subAgentCount", { count: agentCount })}
          >
            {entry.subAgents.map((source) => (
              <NavSubAgent key={source.parentToolUseId} source={source} />
            ))}
          </NavGroup>
        )}
        {fileCount > 0 && (
          <NavGroup
            icon={<FileTextIcon className="size-3.5" />}
            label={t("fileCount", { count: fileCount })}
            aside={
              <DiffStats
                additions={entry.additions}
                deletions={entry.deletions}
              />
            }
          >
            {entry.files.map((file) => (
              <NavFile
                key={file.id}
                file={file}
                diffOpen={openDiffs[file.id] ?? false}
                view={view}
                folderPath={folderPath}
                groupLabel={entry.turnId}
                onToggleDiff={onToggleDiff}
                onOpenFile={onOpenFile}
                onOpenDiffInTab={onOpenDiffInTab}
                onSwitchView={onSwitchView}
              />
            ))}
          </NavGroup>
        )}
      </div>
    </div>
  )
})

/**
 * The chevron that opens or closes what is under a row — a message's round, a
 * file's diff — at the row's end. Its icon sits at the box's end, so it lines
 * up with the section header's chevron above it, which takes no box: the
 * panel's chevrons end in one column, on the hairlines' end. Its hover turns
 * the icon only.
 */
const DISCLOSURE =
  "flex size-5 shrink-0 items-center justify-end rounded-md text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50"

/** A small icon button: its hover turns the icon, with a faint tint of the
 *  surface's ink, never the page colour a background image would not show
 *  through. */
const tool =
  "flex size-5 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none transition-colors hover:bg-foreground/5 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50"

/** A sub-agent of an open message: one it started, or, in a conversation from
 *  before agents had names, one it delegated to. */
const NavSubAgent = memo(function NavSubAgent({
  source,
}: {
  source: SubAgentSource
}) {
  return isStartedAgent(source) ? (
    <NavStartedAgent source={source} />
  ) : (
    <NavDelegation source={source} />
  )
})

function NavStartedAgent({ source }: { source: StartedAgentSource }) {
  const { conversationId, started } = source
  const agent = useCollabSelect(conversationId, (tree) =>
    agentOfCall(tree, conversationId, started)
  )
  const live = useCollabAgentLive(agent)
  const identity = useCollabIdentity(agent, started.agentType)
  return (
    <NavSubAgentLine
      identity={identity}
      name={agent?.name ?? started.name ?? undefined}
      status={live.status ? collabStepStatus(live.status) : "succeeded"}
      word={
        live.status ? (
          <CollabStatusWord
            status={live.status}
            pausedUntil={live.pausedUntil}
          />
        ) : null
      }
      task={
        started.title ?? agent?.title ?? started.task ?? agent?.task ?? null
      }
      opens={
        agent && !agent.deleted
          ? { kind: "collab", conversationId: agent.conversation_id }
          : null
      }
    />
  )
}

function NavDelegation({ source }: { source: DelegationCardSource }) {
  const { identity, task, status, errorCode, childConversationId } =
    useDelegationCardModel(source)
  return (
    <NavSubAgentLine
      identity={identity}
      resumed={source.taskIdHint != null}
      status={delegationStepStatus(status)}
      word={<DelegationStatusWord status={status} errorCode={errorCode} />}
      task={task}
      opens={
        childConversationId != null ? { kind: "delegation", source } : null
      }
    />
  )
}

/**
 * A sub-agent as the transcript's activity draws it: its logo in a status ring
 * — turning while it works, amber while it waits on the user, red once it
 * failed — who it is and how it is doing in words, and what it is for under
 * them.
 * Once it has a conversation the whole line opens it, the ↗ at its end saying
 * so; hovering it turns its name and the arrow the accent colour.
 */
function NavSubAgentLine({
  identity,
  name,
  resumed = false,
  status,
  word,
  task,
  opens,
}: {
  identity: DelegationIdentity
  /** What the agent that started it calls it. */
  name?: string
  /** A `resume_delegation` brought it back. */
  resumed?: boolean
  status: StepStatus
  word: ReactNode
  task: string | null
  opens: OpenedSubAgent | null
}) {
  const t = useTranslations("Folder.chat.delegation")
  const tActivity = useTranslations("Folder.chat.activity")
  const viewerHost = useSessionViewerHost()
  const openInPanel = useContext(OpenNavSubAgentContext)
  const nameClass =
    "min-w-0 truncate font-semibold text-foreground transition-colors group-hover/agent:text-primary"
  // The panel brings its own viewer host; without one there is nowhere to
  // show the conversation, and the line only reports.
  const openable = opens !== null && viewerHost !== null

  const body = (
    <>
      {/* What the ring says, the words beside it say too. */}
      <span
        aria-hidden="true"
        className="flex h-5 w-5 shrink-0 items-center justify-center"
      >
        <RailIcon
          glyph={<DelegationIdentityGlyph identity={identity} />}
          status={status}
          label={tActivity("kind.agent")}
        />
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex h-5 min-w-0 items-center gap-1.5 text-xs">
          {identity.agentType || !name ? (
            <DelegationIdentityName
              identity={identity}
              className={cn(nameClass, name && "max-w-[50%] shrink-0")}
            />
          ) : null}
          {name ? (
            <>
              {identity.agentType ? <NameDot /> : null}
              <span dir="auto" className={cn(nameClass, "font-medium")}>
                {name}
              </span>
            </>
          ) : null}
          {resumed ? (
            <span
              title={t("resumed")}
              className="flex shrink-0 text-muted-foreground"
            >
              <RotateCcw aria-hidden="true" className="size-3" />
            </span>
          ) : null}
          <span className="ms-auto shrink-0 text-2xs text-muted-foreground">
            {word}
          </span>
          {/* The arrow's place is kept on a line that can't open, so the
              status words of every line end in one column. */}
          <span className="flex w-3.5 shrink-0 justify-center">
            {openable ? (
              <ArrowUpRightIcon
                aria-hidden="true"
                className="size-3.5 text-muted-foreground transition-colors group-hover/agent:text-primary rtl:-scale-x-100"
              />
            ) : null}
          </span>
        </span>
        {task ? (
          <span
            dir="auto"
            title={task}
            className="block truncate text-2xs leading-4 text-muted-foreground"
          >
            {task}
          </span>
        ) : null}
      </span>
    </>
  )

  const line = "flex w-full min-w-0 items-start gap-2 rounded-lg py-1"
  if (opens && viewerHost) {
    return (
      <button
        type="button"
        data-testid="nav-sub-agent"
        title={t("openDetail")}
        onClick={() => {
          if (openInPanel) openInPanel(opens)
          else viewerHost.open(opens)
        }}
        className={cn(
          line,
          "group/agent text-start outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
        )}
      >
        {body}
      </button>
    )
  }
  return (
    <div data-testid="nav-sub-agent" className={line}>
      {body}
    </div>
  )
}

type FileMode = "added" | "modified" | "deleted"

const MODE_ICON: Record<FileMode, typeof FilePen> = {
  added: FilePlus2,
  modified: FilePen,
  deleted: FileMinus2,
}

/** A path as a diff's title bar writes it: its folder muted and cut first —
 *  from its start, so the folders nearest the file stay — its name whole. */
function PathLabel({ name, dir }: { name: string; dir: string }) {
  return (
    <span className="flex min-w-0 items-baseline font-mono">
      {dir ? (
        <span dir="rtl" className="min-w-0 truncate text-muted-foreground">
          {/* Marks keep the path's own order inside the RTL box. */}
          {"\u200e" + dir + "/\u200e"}
        </span>
      ) : null}
      <span dir="ltr" className="shrink-0 text-foreground">
        {name}
      </span>
    </span>
  )
}

/**
 * A changed file of an open message, as the transcript's activity draws an
 * edit: a line with its icon, its name and folder and its counts, which folds
 * its diff open under it — the name itself opens the file in the workspace's
 * file tabs (a deleted file has none, so its name is plain text). The diff
 * comes in a panel of its own under a title bar, as an edit's does in the
 * transcript: the file, its counts, and the switch between inline and side by
 * side and the button that opens it whole in a file tab — on the panel, not
 * on the line.
 */
const NavFile = memo(function NavFile({
  file,
  diffOpen,
  view,
  folderPath,
  groupLabel,
  onToggleDiff,
  onOpenFile,
  onOpenDiffInTab,
  onSwitchView,
}: {
  file: FileChangeStat
  diffOpen: boolean
  view: DiffViewMode
  folderPath: string | undefined
  /** Keys the diff's file tab to the message, so the same file changed by
   *  two messages opens as two tabs. */
  groupLabel: string
  onToggleDiff: (fileId: string) => void
  onOpenFile: (path: string) => void
  onOpenDiffInTab: (file: FileChangeStat, groupLabel: string) => void
  onSwitchView: (view: DiffViewMode) => void
}) {
  const t = useTranslations("Folder.chat.messageNav")
  const tDiff = useTranslations("Folder.diffPreview")
  const tCommon = useTranslations("Folder.common")
  const displayPath = toFolderRelativePath(file.path, folderPath)
  const name = fileNameOf(displayPath)
  const dir =
    displayPath.length > name.length
      ? displayPath.slice(0, displayPath.length - name.length - 1)
      : ""
  const mode: FileMode = isRemovedFileDiff(file.diff)
    ? "deleted"
    : isAddedFileDiff(file.diff)
      ? "added"
      : "modified"
  const ModeIcon = MODE_ICON[mode]
  const toggle = () => onToggleDiff(file.id)
  const stop = (event: MouseEvent) => event.stopPropagation()

  return (
    <div>
      {/* The whole line folds the diff for a pointer; keyboard users have the
          chevron, which says what it does. */}
      <div
        data-testid="nav-file"
        onClick={toggle}
        className="group/file flex h-7 min-w-0 cursor-pointer items-center gap-2 rounded-lg"
      >
        <span
          title={tDiff(`mode.${mode}`)}
          className="flex w-5 shrink-0 justify-center"
        >
          <ModeIcon
            aria-hidden="true"
            className={cn(
              "size-3.5 transition-colors group-hover/file:text-primary",
              diffOpen ? "text-foreground" : "text-muted-foreground"
            )}
          />
        </span>
        {/* The name keeps its width; the folder takes what is left and is
            the first to go, from its start, so its nearest folders stay. */}
        <span className="flex min-w-0 flex-1 items-baseline gap-1.5 ltr:[&>[data-folder]]:text-left">
          {mode === "deleted" ? (
            <span
              title={displayPath}
              className="min-w-0 truncate text-xs text-muted-foreground line-through decoration-muted-foreground/50"
            >
              {name}
            </span>
          ) : (
            <button
              type="button"
              title={t("openFile", { filePath: displayPath })}
              onClick={(event) => {
                stop(event)
                onOpenFile(file.path)
              }}
              className="min-w-0 truncate rounded-sm text-xs text-foreground underline-offset-2 outline-none transition-colors group-hover/file:text-primary hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/50"
            >
              {name}
            </button>
          )}
          {dir && (
            <span
              data-folder=""
              dir="rtl"
              title={displayPath}
              className="min-w-0 flex-1 basis-0 truncate text-2xs text-muted-foreground/80"
            >
              {"\u200e" + dir + "\u200e"}
            </span>
          )}
        </span>
        <DiffStats additions={file.additions} deletions={file.deletions} />
        <button
          type="button"
          aria-expanded={diffOpen}
          aria-label={t(diffOpen ? "hideDiff" : "showDiff", {
            filePath: displayPath,
          })}
          onClick={(event) => {
            stop(event)
            toggle()
          }}
          className={DISCLOSURE}
        >
          {/* As a message's: along the line while folded, down at the diff
              once it shows. */}
          <ChevronDown
            aria-hidden="true"
            className={cn(
              "size-3.5 motion-safe:transition-transform",
              !diffOpen && "-rotate-90 rtl:rotate-90"
            )}
          />
        </button>
      </div>
      {diffOpen && (
        // The panel an edit's diff opens in, in the transcript: the page
        // colour under a hairline, translucent over a background image, a
        // title bar over the code. Under the file's text, like every line of
        // the round.
        <div
          data-testid="nav-file-diff"
          className="ws-msg-card ws-msg-panel ms-7 mt-0.5 mb-1.5 overflow-hidden rounded-lg border border-border bg-background"
        >
          <div className="flex h-7 min-w-0 items-center gap-2 border-b border-border/60 bg-foreground/[0.03] ps-2.5 pe-1 text-2xs">
            <span title={displayPath} className="flex min-w-0 flex-1">
              <PathLabel name={name} dir={dir} />
            </span>
            <DiffStats additions={file.additions} deletions={file.deletions} />
            {file.diff && (
              <span className="flex shrink-0 items-center">
                <ViewModeToggle
                  view={view}
                  onSwitch={onSwitchView}
                  className="size-5 rounded-md border-0 bg-transparent hover:bg-foreground/5"
                  iconClassName="size-3.5"
                />
                <button
                  type="button"
                  onClick={() => onOpenDiffInTab(file, groupLabel)}
                  aria-label={tCommon("viewDiff")}
                  title={tCommon("viewDiff")}
                  className={tool}
                >
                  <Maximize2 aria-hidden="true" className="size-3.5" />
                </button>
              </span>
            )}
          </div>
          <CompactDiff diffText={file.diff ?? ""} view={view} />
        </div>
      )}
    </div>
  )
})
