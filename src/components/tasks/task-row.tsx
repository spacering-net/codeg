"use client"

import { Fragment } from "react"
import { useTranslations } from "next-intl"
import { CircleAlert, MoreHorizontal } from "lucide-react"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import { formatRelative } from "@/components/conversations/sidebar-conversation-grouping"
import { cn } from "@/lib/utils"
import { useFolderForgeProvider } from "@/lib/forge-provider-cache"
import {
  isLiveStatus,
  MergeQueuedChip,
  ScheduleChip,
  statusAccent,
  StatusChip,
  StatusText,
  TaskAgentMark,
  useLiveNote,
  WorktreeRemovedChip,
} from "./task-card"
import { columnSaysStatus } from "./board-columns"
import { isDeferred } from "./task-acceptance"
import {
  buildTaskActions,
  type TaskActionHandlers,
  type TaskActionItem,
} from "./task-actions"
import type { WorkTask } from "@/lib/types"

/**
 * The list's column geometry, shared verbatim by the header (TaskList) and
 * every row. EVERY column except the title is fixed-width on purpose: the title
 * is the only flexible one, so it alone absorbs the difference between rows and
 * the remaining columns line up in true vertical rules. Let any of the others
 * size to its content and each row starts its meta at a different x — which is
 * exactly the raggedness a list exists to remove.
 *
 * Columns drop right-to-left as the window narrows: location first, then the
 * diffstat, then the timestamp. The title and the actions are what a row cannot
 * lose.
 */
export const TASK_LIST_CELLS = {
  status: "w-[6.5rem] shrink-0",
  title: "min-w-0 flex-1",
  location: "hidden w-[11rem] shrink-0 overflow-hidden lg:flex",
  changes: "hidden w-[4.5rem] shrink-0 justify-end md:flex",
  updated: "hidden w-[3rem] shrink-0 justify-end sm:flex",
  /** Five 24px buttons with 4px gutters = 136px, the widest action set any
   *  status offers (failed: retry / edit / handle later / archive / session).
   *  Icon-only, so this width is locale-independent — and fixed, so the right
   *  edge is a rule rather than a ragged margin. */
  actions: "w-[8.5rem] shrink-0 justify-end",
} as const

/** Horizontal rhythm of one list line — header and rows share it. */
export const TASK_LIST_LINE = "flex items-center gap-3 px-3"

interface TaskRowProps extends TaskActionHandlers {
  task: WorkTask
  folderName: string | null
  /** Shared render-tick timestamp for relative times (refreshed by the page). */
  now: number
  /** Place in line when this task is waiting to merge (see `mergeQueueRanks`). */
  mergeQueueRank?: number
  onOpen: () => void
}

/**
 * What a list row shows of its task — shared by the table's row and the
 * phone's stacked one, so the two cannot say different things.
 */
function useTaskRowModel(
  task: WorkTask,
  now: number,
  handlers: TaskActionHandlers
) {
  const t = useTranslations("Tasks")
  const liveNote = useLiveNote(task, now)
  const archived = task.archived_at != null
  // Words the "create PR" beside "merge" (PR vs MR) for a task with no forge
  // record of its own — read once per project, shared by its rows.
  const folderProvider = useFolderForgeProvider(
    task.status === "review" &&
      task.source_meta == null &&
      task.delivery == null
      ? task.folder_id
      : null
  )
  const { primary, companion, secondaries } = buildTaskActions(
    task,
    t,
    handlers,
    folderProvider
  )
  // The filled primary is reserved for "this one is waiting on you". An
  // archived task is settled by definition, however it got there — and one
  // put aside to handle later is, by the user's own word, not waiting yet.
  const needsUser =
    !archived &&
    !isDeferred(task) &&
    (task.status === "review" ||
      task.status === "awaiting_input" ||
      task.status === "failed")

  const showError = Boolean(
    task.last_error && (task.status === "failed" || task.status === "review")
  )
  const note = showError
    ? task.last_error
    : (liveNote ?? (task.status === "review" ? task.result_summary : null))
  return {
    archived,
    primary,
    companion,
    secondaries,
    needsUser,
    showError,
    note,
  }
}

function taskWhen(task: WorkTask, now: number): string {
  return formatRelative(
    task.finished_at ?? task.settled_at ?? task.started_at ?? task.created_at,
    now
  )
}

/**
 * One list-view row: the same task the board draws as a card, laid out on a
 * single line so many of them can be scanned at once. It carries the same
 * action set the card does (`buildTaskActions`, so the two surfaces cannot
 * drift) — presented differently, because a list has different jobs than a
 * board:
 *
 * - Every action is an icon button, all of them visible at once and all of them
 *   named by a hover tooltip. A list is scanned, not read: at this density the
 *   glyphs are quicker than words, and nothing is one click deeper than
 *   anything else.
 * - They are graded in three steps rather than drawn alike: the primary is
 *   filled ONLY when the task is waiting on the user (review / awaiting input /
 *   failed), outlined otherwise, and the secondaries are ghosts. A column of
 *   identical filled buttons is a wall, not a hierarchy; this way the rows that
 *   need a decision are the ones that catch the eye.
 *
 * A second line appears only when the task has something to say: the error of
 * a failed one, the live progress of a running one, the summary of a reviewed
 * one. Everything else stays in the detail sheet, which the row opens.
 */
export function TaskRow({
  task,
  folderName,
  now,
  mergeQueueRank,
  onOpen,
  ...handlers
}: TaskRowProps) {
  const {
    archived,
    primary,
    companion,
    secondaries,
    needsUser,
    showError,
    note,
  } = useTaskRowModel(task, now, handlers)
  const when = taskWhen(task, now)
  const hasStat = task.files_changed != null && task.files_changed > 0

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onOpen}
      onKeyDown={(e) => {
        // Only the row's own focus opens the sheet: Enter/Space on a nested
        // action button bubbles up here, and preventing the default would
        // swallow that button's activation and open the sheet instead.
        if (e.target !== e.currentTarget) return
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault()
          onOpen()
        }
      }}
      className={cn(
        "group/row relative min-h-[2.875rem] cursor-pointer py-2 text-left transition-colors",
        TASK_LIST_LINE,
        "hover:bg-accent/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        archived && "opacity-60"
      )}
    >
      {/* Leading accent — the board's column marker, turned on its side. It is
          what lets the eye group a long list by state before reading a word. */}
      <span
        className={cn("absolute inset-y-0 left-0 w-[2px]", statusAccent(task))}
        aria-hidden="true"
      />

      <div className={cn(TASK_LIST_CELLS.status, "flex")}>
        <StatusChip task={task} className="max-w-full" />
      </div>

      {/* The mark sits in a gutter of its own rather than inline with the
          title: a row's second line would otherwise start 20px to the left of
          the first, and one ragged edge inside the cell undoes what the fixed
          columns are for. mt-[0.125rem] centres it on the title line, which is
          where it belongs when a note pushes the block taller. */}
      <div className={cn(TASK_LIST_CELLS.title, "flex items-start gap-1.5")}>
        <TaskAgentMark task={task} className="mt-[0.125rem]" />
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="truncate text-[0.8125rem] font-medium leading-snug">
              {task.title}
            </span>
            {/* Inline rather than in a slot of its own: a planned start is
                rare, and a dedicated column would cost every row its alignment
                to serve a handful. Renders nothing when there is no plan. */}
            <ScheduleChip task={task} />
            {/* Same reasoning: a queued merge and a deleted worktree are the
                exception, and the row must say so wherever the board card
                would. */}
            <MergeQueuedChip task={task} rank={mergeQueueRank} />
            <WorktreeRemovedChip task={task} />
          </div>
          {note ? (
            <span
              className={cn(
                "flex min-w-0 items-center gap-1 text-[0.6875rem] leading-snug",
                showError ? "text-destructive" : "text-muted-foreground",
                !showError && isLiveStatus(task) && "italic"
              )}
            >
              {showError ? (
                <CircleAlert className="size-3 shrink-0" aria-hidden="true" />
              ) : null}
              <span className="truncate">{note}</span>
            </span>
          ) : null}
        </div>
      </div>

      {/* The three meta columns always render their box, empty or not — that is
          what holds the vertical rules when a task has no branch or no diff. */}
      <div
        className={cn(
          TASK_LIST_CELLS.location,
          "items-center gap-1.5 text-[0.6875rem] text-muted-foreground"
        )}
      >
        {folderName ? <span className="truncate">{folderName}</span> : null}
        {folderName && task.work_branch ? (
          <span className="shrink-0 text-muted-foreground/40">/</span>
        ) : null}
        {task.work_branch ? (
          <span className="truncate font-mono text-[0.625rem]">
            {task.work_branch}
          </span>
        ) : null}
      </div>
      <div
        className={cn(
          TASK_LIST_CELLS.changes,
          "items-center gap-1 font-mono text-[0.625rem] tabular-nums"
        )}
      >
        {hasStat ? (
          <>
            <span className="text-emerald-600 dark:text-emerald-400">
              +{task.additions ?? 0}
            </span>
            <span className="text-destructive">-{task.deletions ?? 0}</span>
          </>
        ) : null}
      </div>
      <div
        className={cn(
          TASK_LIST_CELLS.updated,
          "items-center text-[0.6875rem] tabular-nums text-muted-foreground"
        )}
      >
        {when}
      </div>

      <div className={cn(TASK_LIST_CELLS.actions, "flex items-center gap-1")}>
        {primary ? (
          <RowIconAction
            item={primary}
            variant={needsUser ? "default" : "outline"}
          />
        ) : null}
        {companion ? (
          <RowIconAction item={companion} variant="outline" />
        ) : null}
        {secondaries.map((item) => (
          <RowIconAction key={item.label} item={item} variant="ghost" />
        ))}
      </div>
    </div>
  )
}

/**
 * The list's row on a phone, where there is no width for columns: the same
 * task, stacked. The title leads and may take two lines, with "more" at its
 * end; under it, on one line, the status where the section's heading leaves it
 * open, where the task lives, its diff and its age; then the note. All of it is
 * plain text on the title's edge, as the heading is (`ListHeading`): the marks
 * have the column before it to themselves. No accent down the row's edge, which
 * here is the screen's. The actions are behind "more" — a menu that names each
 * one beside its icon, since a touch screen has no hover to explain a bare
 * glyph.
 */
export function TaskRowStacked({
  task,
  folderName,
  now,
  mergeQueueRank,
  onOpen,
  ...handlers
}: TaskRowProps) {
  const t = useTranslations("Tasks")
  const { archived, primary, companion, secondaries, showError, note } =
    useTaskRowModel(task, now, handlers)
  const when = taskWhen(task, now)
  const hasStat = task.files_changed != null && task.files_changed > 0
  const statusSaid = columnSaysStatus(task)
  const facts = [
    statusSaid ? null : <StatusText key="status" task={task} />,
    folderName || task.work_branch ? (
      <span key="place" className="truncate">
        {folderName}
        {folderName && task.work_branch ? (
          <span className="mx-1 text-muted-foreground/40">/</span>
        ) : null}
        {task.work_branch ? (
          <span className="font-mono text-[0.6875rem]">{task.work_branch}</span>
        ) : null}
      </span>
    ) : null,
    hasStat ? (
      <span
        key="stat"
        className="inline-flex shrink-0 gap-1 font-mono text-[0.6875rem] tabular-nums"
      >
        <span className="text-emerald-600 dark:text-emerald-400">
          +{task.additions ?? 0}
        </span>
        <span className="text-destructive">-{task.deletions ?? 0}</span>
      </span>
    ) : null,
    when ? (
      <span key="when" className="shrink-0 tabular-nums">
        {when}
      </span>
    ) : null,
  ].filter((fact) => fact !== null)
  const actions = [
    ...(primary ? [primary] : []),
    ...(companion ? [companion] : []),
  ]

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onOpen}
      onKeyDown={(e) => {
        // As the table's row: only the row's own focus opens the sheet.
        if (e.target !== e.currentTarget) return
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault()
          onOpen()
        }
      }}
      className={cn(
        // The phone's gutter on both sides (`mobile-metrics`): "more" is a
        // round button, so its glyph rather than its edge ends on it.
        "flex cursor-pointer gap-2.5 py-2.5 ps-4 pe-2 text-start transition-colors",
        "hover:bg-muted/50 active:bg-muted/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        archived && "opacity-60"
      )}
    >
      <TaskAgentMark task={task} className="mt-[0.1875rem] size-4" />

      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div className="flex min-w-0 items-start gap-1">
          <span className="line-clamp-2 min-w-0 flex-1 break-words text-[0.9375rem] font-medium leading-snug">
            {task.title}
          </span>
          {actions.length > 0 || secondaries.length > 0 ? (
            <TaskRowMoreMenu
              label={t("moreActions")}
              actions={actions}
              secondaries={secondaries}
            />
          ) : null}
        </div>

        {/* A screen reader goes from row to row, past the headings. */}
        {statusSaid ? <StatusText task={task} className="sr-only" /> : null}
        {facts.length > 0 ? (
          <div className="flex min-w-0 items-baseline gap-1.5 pe-2 text-xs text-muted-foreground">
            {facts.map((fact, index) => (
              <Fragment key={fact.key}>
                {index > 0 ? (
                  <span className="opacity-50" aria-hidden="true">
                    ·
                  </span>
                ) : null}
                {fact}
              </Fragment>
            ))}
          </div>
        ) : null}

        {/* The exceptions, on a line of their own: none on most rows. */}
        <div className="flex min-w-0 flex-wrap gap-1 pe-2 empty:hidden">
          <ScheduleChip task={task} />
          <MergeQueuedChip task={task} rank={mergeQueueRank} />
          <WorktreeRemovedChip task={task} />
        </div>

        {note ? (
          <span
            className={cn(
              "line-clamp-2 min-w-0 pe-2 text-[0.8125rem] leading-snug break-words",
              showError ? "text-destructive" : "text-muted-foreground",
              !showError && isLiveStatus(task) && "italic"
            )}
          >
            {note}
          </span>
        ) : null}
      </div>
    </div>
  )
}

/**
 * A stacked row's "more": every action of the task in one menu, the leading
 * ones (what the status asks for) above a rule and the rest below it.
 *
 * The menu is portalled, but React still bubbles its clicks through the
 * component tree — up to the row, which would open the detail sheet over
 * whatever the action just opened. The trigger and the menu both stop them.
 */
function TaskRowMoreMenu({
  label,
  actions,
  secondaries,
}: {
  label: string
  actions: TaskActionItem[]
  secondaries: TaskActionItem[]
}) {
  const item = (action: TaskActionItem) => (
    <DropdownMenuItem
      key={action.label}
      className="items-start py-2.5"
      onSelect={() => action.onClick()}
    >
      <action.icon className="mt-0.5 text-muted-foreground" aria-hidden />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span>{action.label}</span>
        {action.hint ? (
          <span className="text-xs leading-snug text-muted-foreground">
            {action.hint}
          </span>
        ) : null}
      </span>
    </DropdownMenuItem>
  )
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          className="-my-1 shrink-0 rounded-4xl text-muted-foreground data-[state=open]:bg-muted"
          aria-label={label}
          title={label}
          onClick={(e) => e.stopPropagation()}
        >
          <MoreHorizontal className="size-[1.125rem]" aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        className="w-auto max-w-[17rem] min-w-44"
        onClick={(e) => e.stopPropagation()}
      >
        {actions.map(item)}
        {actions.length > 0 && secondaries.length > 0 ? (
          <DropdownMenuSeparator />
        ) : null}
        {secondaries.map(item)}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * One action of a row. The label is a tooltip rather than a native `title`
 * (which would double up with it) and an `aria-label` — a Radix tooltip only
 * describes the trigger, so the button still needs a name of its own.
 */
function RowIconAction({
  item,
  variant,
}: {
  item: TaskActionItem
  variant: "default" | "outline" | "ghost"
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          size="icon-xs"
          variant={variant}
          className={cn(
            "rounded-4xl",
            variant === "ghost" && "text-muted-foreground hover:text-foreground"
          )}
          aria-label={item.label}
          onClick={(e) => {
            // The row itself opens the detail sheet — keep actions local.
            e.stopPropagation()
            item.onClick()
          }}
        >
          <item.icon aria-hidden="true" />
        </Button>
      </TooltipTrigger>
      <TooltipContent side="top">
        {item.hint ? (
          // Named first, then explained: icon-only, the tooltip is the only
          // place this button says what it is.
          <div className="flex flex-col gap-0.5">
            <span className="font-medium">{item.label}</span>
            <span className="opacity-80">{item.hint}</span>
          </div>
        ) : (
          item.label
        )}
      </TooltipContent>
    </Tooltip>
  )
}
