"use client"

import {
  createContext,
  memo,
  useCallback,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import {
  Virtualizer,
  type CustomItemComponentProps,
  type VirtualizerHandle,
} from "virtua"
import {
  Circle,
  CircleAlert,
  CircleCheck,
  CircleDot,
  ListFilter,
  type LucideIcon,
} from "lucide-react"
import {
  MOBILE_SECTION_COUNT,
  MOBILE_SECTION_HEADING,
} from "@/components/mobile/mobile-metrics"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { TooltipProvider } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import {
  COLUMN_LABEL_KEYS,
  sectionTasks,
  type BoardColumnId,
} from "./board-columns"
import type { TaskActionHandlers } from "./task-actions"
import {
  TASK_LIST_CELLS,
  TASK_LIST_LINE,
  TaskRow,
  TaskRowStacked,
} from "./task-row"
import type { WorkTask } from "@/lib/types"

interface TaskListProps {
  tasks: WorkTask[]
  /** folder id → display name, for the location column. */
  folderNames: Map<number, string>
  /** Shared render-tick timestamp for relative times (refreshed by the page). */
  now: number
  /** task id → place in its project's merge queue (see `mergeQueueRanks`). */
  mergeQueueRanks: Map<number, number>
  /** Whether a status filter is narrowing the list — drives the empty state's
   *  offer to clear it, instead of leaving a dead end. */
  filtered: boolean
  onClearFilter: () => void
  /** Present when a recent-update window is narrowing the list. */
  onClearTimeFilter?: () => void
  /** The keyword search narrowing the list, or null when there is none. An
   *  empty list under a search names the query and offers to clear it. */
  searchQuery?: string | null
  onClearSearch?: () => void
  onOpen: (taskId: number) => void
  handlersFor: (task: WorkTask) => TaskActionHandlers
  /** No columns: each row stacked (`TaskRowStacked`) and no column header —
   *  a phone's width, where the columns would leave the title a few
   *  letters. The rows are in sections, one per board column, each under its
   *  name: with no column of its own the status is a small chip in the row. */
  stacked?: boolean
}

/**
 * The list view: one bounded card (a phone's `stacked` list has none, nor the
 * header) with a fixed column header and a scrolling body, rather than a stack of rows that scrolls the whole page. The header is
 * what makes the columns read as columns — and it shares TASK_LIST_CELLS with
 * the rows, so the two cannot drift out of alignment.
 *
 * pt-2, the same as the board's grid: switching views must not shift the
 * content rail, and one number for both is what keeps that true as either view
 * changes. With the toolbar's pb-2 that puts 16px under the pills, matching the
 * pt-4 above them.
 */
export function TaskList({
  tasks,
  folderNames,
  now,
  mergeQueueRanks,
  filtered,
  onClearFilter,
  onClearTimeFilter,
  searchQuery = null,
  onClearSearch,
  onOpen,
  handlersFor,
  stacked = false,
}: TaskListProps) {
  const t = useTranslations("Tasks")

  // Nothing here but a way out of each filter that can empty the list.
  const empty =
    tasks.length === 0 ? (
      <div
        className={cn(
          "flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center",
          stacked && "pb-[var(--mobile-tabbar-inset,2rem)]"
        )}
      >
        <ListFilter
          className="size-8 text-muted-foreground/40"
          aria-hidden="true"
        />
        <p className="text-xs text-muted-foreground">
          {searchQuery
            ? t("searchNoResults", { query: searchQuery })
            : t("listEmpty")}
        </p>
        {/* Offer a way out of each filter that can empty this list. */}
        <div className="flex flex-wrap items-center justify-center gap-2">
          {searchQuery && onClearSearch ? (
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={onClearSearch}
            >
              {t("clearSearch")}
            </Button>
          ) : null}
          {filtered ? (
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={onClearFilter}
            >
              {t("statusFilterAll")}
            </Button>
          ) : null}
          {onClearTimeFilter ? (
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={onClearTimeFilter}
            >
              {t("timeFilterAll")}
            </Button>
          ) : null}
        </div>
      </div>
    ) : null

  const rows = (
    <TaskListRows
      tasks={tasks}
      folderNames={folderNames}
      now={now}
      mergeQueueRanks={mergeQueueRanks}
      onOpen={onOpen}
      handlersFor={handlersFor}
      stacked={stacked}
    />
  )

  // A phone's list is the page itself, as its conversations are: no card
  // around it, its rows from edge to edge, scrolling on under the floating
  // tab bar with room after the last one to clear it.
  if (stacked) {
    return empty ?? rows
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col px-4 pb-4 pt-2">
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-foreground/15 bg-card ws-msg-card">
        {/* Column header. Quiet on purpose — it labels, it doesn't compete. */}
        <div
          className={cn(
            TASK_LIST_LINE,
            "shrink-0 border-b border-border/60 bg-muted/30 py-1.5 text-[0.625rem] font-medium tracking-wide text-muted-foreground"
          )}
        >
          <div className={TASK_LIST_CELLS.status}>{t("listColStatus")}</div>
          {/* pl-5 clears the rows' agent-mark gutter (14px mark + 6px gap), so
            the heading sits over the titles rather than over their icons. */}
          <div
            className={cn(
              TASK_LIST_CELLS.title,
              "flex items-center gap-1.5 pl-5"
            )}
          >
            {t("listColTask")}
            <span className="rounded-4xl bg-muted/70 px-1.5 py-0.5 text-[0.625rem] font-medium leading-none tabular-nums">
              {tasks.length}
            </span>
          </div>
          <div className={TASK_LIST_CELLS.location}>{t("listColLocation")}</div>
          <div className={TASK_LIST_CELLS.changes}>{t("listColChanges")}</div>
          <div className={TASK_LIST_CELLS.updated}>{t("listColUpdated")}</div>
          {/* Unlabelled: the actions column heads a set of buttons, not data. */}
          <div className={TASK_LIST_CELLS.actions} aria-hidden="true" />
        </div>
        {empty ?? rows}
      </div>
    </div>
  )
}

/** What the list scrolls: tasks, and in a phone's list the sections'
 *  headings between them. */
type ListItem =
  | { kind: "task"; task: WorkTask }
  | { kind: "heading"; column: BoardColumnId; count: number }

function listItems(tasks: WorkTask[], inSections: boolean): ListItem[] {
  const rows = (of: WorkTask[]) =>
    of.map((task): ListItem => ({ kind: "task", task }))
  if (!inSections) return rows(tasks)
  return sectionTasks(tasks).flatMap((section): ListItem[] => [
    { kind: "heading", column: section.column, count: section.tasks.length },
    ...rows(section.tasks),
  ])
}

/** The list's items, and which of them is the heading of the section at its
 *  top (-1: none). */
const SectionsContext = createContext<{ items: ListItem[]; top: number }>({
  items: [],
  top: -1,
})

/** An item's box. The heading of the section at the top holds there while its
 *  rows scroll under it, until the next one moves over it. */
function SectionItemBox({
  children,
  style,
  index,
  ref,
}: CustomItemComponentProps) {
  const { items, top } = useContext(SectionsContext)
  const heading = items[index]?.kind === "heading"
  return (
    <div
      ref={ref}
      style={{
        ...style,
        ...(heading && { zIndex: 1 }),
        ...(heading && index === top && { position: "sticky", top: 0 }),
      }}
    >
      {children}
    </div>
  )
}

/**
 * The scrolling rows, of which only those near the viewport are mounted: the
 * list shows every task there is, and each row brings its own menu or
 * tooltips. Heights vary (a title or a note may wrap), so they are measured.
 */
function TaskListRows({
  tasks,
  folderNames,
  now,
  mergeQueueRanks,
  onOpen,
  handlersFor,
  stacked,
}: Pick<
  TaskListProps,
  "tasks" | "folderNames" | "now" | "mergeQueueRanks" | "onOpen" | "handlersFor"
> & { stacked: boolean }) {
  // The Virtualizer binds to the scroll area's real viewport, so it waits for
  // that element (see `ScrollArea`'s `onViewportRef`).
  const viewportRef = useRef<HTMLElement | null>(null)
  const [viewportReady, setViewportReady] = useState(false)
  const handleViewportRef = useCallback((element: HTMLElement | null) => {
    viewportRef.current = element
    setViewportReady(element != null)
  }, [])

  const items = useMemo(() => listItems(tasks, stacked), [tasks, stacked])
  const virtualizerRef = useRef<VirtualizerHandle>(null)
  const [foundTop, setFoundTop] = useState(-1)
  const findTop = useCallback(() => {
    const list = virtualizerRef.current
    if (!list) return
    let index = Math.min(
      list.findItemIndex(list.scrollOffset),
      items.length - 1
    )
    while (index >= 0 && items[index].kind !== "heading") index -= 1
    setFoundTop(index)
  }, [items])
  // Tasks that came, went or moved on, without a scroll.
  useLayoutEffect(findTop, [findTop, viewportReady])
  // The one found may be gone with the tasks that went.
  const top = items[foundTop]?.kind === "heading" ? foundTop : -1
  const sections = useMemo(() => ({ items, top }), [items, top])

  // One tooltip provider for the whole list: the rows' action tooltips share
  // its skip-delay, so sweeping across a row's buttons names them instantly
  // while merely crossing the list doesn't flash one.
  return (
    <TooltipProvider delayDuration={400}>
      <ScrollArea
        className="min-h-0 flex-1"
        // Right after mount, not when idle: there are no rows until then.
        defer={false}
        onViewportRef={handleViewportRef}
      >
        <div
          className={
            stacked ? "pb-[var(--mobile-tabbar-inset,1rem)]" : undefined
          }
        >
          {viewportReady ? (
            <SectionsContext value={sections}>
              <Virtualizer
                ref={virtualizerRef}
                scrollRef={viewportRef}
                data={items}
                item={stacked ? SectionItemBox : undefined}
                keepMounted={top < 0 ? undefined : [top]}
                onScroll={stacked ? findTop : undefined}
                bufferSize={400}
              >
                {(item, index) =>
                  item.kind === "heading" ? (
                    <ListHeading
                      key={item.column}
                      column={item.column}
                      count={item.count}
                    />
                  ) : (
                    <TaskListItem
                      key={item.task.id}
                      task={item.task}
                      folderName={folderNames.get(item.task.folder_id) ?? null}
                      now={now}
                      mergeQueueRank={mergeQueueRanks.get(item.task.id)}
                      onOpenTask={onOpen}
                      handlersFor={handlersFor}
                      stacked={stacked}
                      divided={!stacked && index < items.length - 1}
                    />
                  )
                }
              </Virtualizer>
            </SectionsContext>
          ) : null}
        </div>
      </ScrollArea>
    </TooltipProvider>
  )
}

const SECTION_MARKS: Record<BoardColumnId, { icon: LucideIcon; tone: string }> =
  {
    attention: { icon: CircleAlert, tone: "text-amber-500" },
    inProgress: { icon: CircleDot, tone: "text-primary" },
    todo: { icon: Circle, tone: "" },
    done: { icon: CircleCheck, tone: "text-emerald-500" },
  }

/** A section's heading, as the phone's conversations have them, with a mark:
 *  over the agents' of its rows, as its name is over their titles. */
const ListHeading = memo(function ListHeading({
  column,
  count,
}: {
  column: BoardColumnId
  count: number
}) {
  const t = useTranslations("Tasks")
  const { icon: Icon, tone } = SECTION_MARKS[column]
  return (
    <h2 className={MOBILE_SECTION_HEADING}>
      {/* With the heading's gap, as far from the name as a row's is. */}
      <Icon className={cn("me-0.5 mb-0.5 size-4 shrink-0", tone)} aria-hidden />
      {t(COLUMN_LABEL_KEYS[column])}
      <span className={MOBILE_SECTION_COUNT}>{count}</span>
    </h2>
  )
})

/**
 * A row of the list, drawn again only when what it shows changes: a list can
 * hold hundreds, and one task moving on must not draw the others again. The
 * list's callbacks must be stable (`useTaskDialogs`' are).
 */
const TaskListItem = memo(function TaskListItem({
  task,
  folderName,
  now,
  mergeQueueRank,
  onOpenTask,
  handlersFor,
  stacked,
  divided,
}: {
  task: WorkTask
  folderName: string | null
  now: number
  mergeQueueRank: number | undefined
  onOpenTask: (taskId: number) => void
  handlersFor: (task: WorkTask) => TaskActionHandlers
  stacked: boolean
  /** A rule under the row. The row's own, not the list's `divide-y`: the
   *  Virtualizer puts each row in an element of its own. */
  divided: boolean
}) {
  const Row = stacked ? TaskRowStacked : TaskRow
  return (
    <div className={divided ? "border-b border-border/50" : undefined}>
      <Row
        task={task}
        folderName={folderName}
        now={now}
        mergeQueueRank={mergeQueueRank}
        onOpen={() => onOpenTask(task.id)}
        {...handlersFor(task)}
      />
    </div>
  )
})
