"use client"

/** The activity's rows (C1, C3): one for each thing — "today"'s row of it,
 *  the matter it stands for, or a routine — in one shape: who or what it is,
 *  its title, one line of where it stands and when, at most one box (why it
 *  failed, why it waits on the owner) — all of it in its title's column —
 *  and a "More" at its end holding what settles it. Pressed, a row with
 *  more to it unfolds the rest in place; what it opens (its session, its
 *  task, its card) is in its "More". */

import { useRef, useState, type ReactNode, type RefObject } from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  Bell,
  Ear,
  Forward,
  ListTodo,
  MessageCircleQuestionMark,
  MessagesSquare,
  ClipboardCheck,
  SquareKanban,
  Undo2,
  type LucideIcon,
} from "lucide-react"
import { AgentIcon } from "@/components/agent-icon"
import { formatRelative } from "@/components/conversations/sidebar-conversation-grouping"
import { Button } from "@/components/ui/button"
import type { TaskActionHandlers } from "@/components/tasks/task-actions"
import type {
  ActivityRow,
  DispatchInfo,
  ItemInfo,
  ItemKind,
  TodayRow,
  WorkTask,
} from "@/lib/types"
import { getAgentLabel } from "@/lib/custom-agents"
import { cn } from "@/lib/utils"
import { markReturn } from "@/stores/personal-agent-return-store"
import { useRoster } from "@/stores/personal-agent-roster-store"
import {
  usePersonalAgentUi,
  type ActivityGroup,
} from "@/stores/personal-agent-ui-store"

import { PanelIcon, PanelItem, type PanelItemProps } from "../../panel-section"
import { RoutineRow } from "../../routines-section"
import {
  canOpenWork,
  WorkGlyph,
  useOpenWork,
  useWorkMeta,
  workTargetOf,
} from "../../shared"
import { HandoffSummary, LabeledRow, LabeledRows } from "../../acceptance-bits"
import { useActivityTranslate } from "../../activity-text"
import { repeatText } from "../../due-text"
import { AnsweredForYou } from "../../event-card"
import {
  LadderChip,
  TaskStrip,
  ViewPrButton,
  WorkStopButton,
  workStoppable,
} from "../../task-strip"
import {
  useTodayRowProps,
  type Opener,
  type OpenWhat,
} from "../../today-section"
import {
  messageWords,
  peerName,
  useWaited,
  useWaitedFor,
  useWhen,
  useWhenInSentence,
} from "../../matter-text"
import {
  hasItemActions,
  MatterActions,
  timeAhead,
  useRowBotName,
  useUndoMatter,
} from "./matter-actions"
import { useActSettle } from "./act-settle"
import { landingTask, useRowActs } from "./row-acts"
import { DismissButton } from "./row-dismiss"
import { RowMenu, type RowMenuHandle } from "./row-menu"
import { RowStopButton, WhyChip } from "./row-why"

/** A piece of work's glyph leading a row, in px at 100% zoom: as a kind's
 *  icon tile. */
export const ROW_AVATAR_SIZE = 24

/** The icon of a matter that is not handed-out work. */
const KIND_ICON: Record<Exclude<ItemKind, "dispatch">, LucideIcon> = {
  reminder: Bell,
  followup: Forward,
  question: MessageCircleQuestionMark,
  message: MessagesSquare,
  when_mentioned: Ear,
}

/** A matter's title: its summary — a message's, what was written (from
 *  its line), with who wrote it when it was written to this assistant. */
function useMatterTitle(): (item: ItemInfo) => string {
  const t = useTranslations("PersonalAgent.items")
  return (item) => {
    const words = item.kind === "message" ? messageWords(item) : null
    if (!words) return item.summary
    // Who it waits on is said on its line: the title is what was written.
    if (!words.toMe) return words.text
    return t("wroteToYou", { name: peerName(item), text: words.text })
  }
}

/** Where the rows open, and what they are drawn with: the page around the
 *  list. */
export interface RowScope {
  now: number
  readOnly: boolean
  inDrawer: boolean
  opener: Opener
  /** The board task's detail sheet. */
  openTask: ((id: number) => void) | null
  /** The board's cancel for task `id` (its dialog): [Stop] on a task no
   *  assistant handed out — of run `runSeq`, the one the row read. */
  cancelTask: ((id: number, runSeq?: number | null) => void) | null
  dispatches: DispatchInfo[]
  /** The five groups (`v2`), or an older codeg's four (`legacy`, 11). */
  mode: "v2" | "legacy"
  /** What the codeg's list can do (`work_retry`, `pr_merge`, ...). */
  can: (capability: string) => boolean
  /** The board's tasks, and what lands one (merge, deliver). */
  tasks: WorkTask[]
  taskHandlers: ((task: WorkTask) => TaskActionHandlers) | null
  /** Whose list it is (`listOf`): what a row acted on leaves (7.4). */
  list: string
}

/** A card in an assistant's conversation, shown: the page switched to it,
 *  the drawer out of the way. */
function useJumpTo(inDrawer: boolean): (bot: number, rowId: number) => void {
  const entries = useRoster()
  return (bot, rowId) => {
    const primary = entries?.find((e) => e.id === bot)?.kind === "primary"
    const ui = usePersonalAgentUi.getState()
    // The drawer closes for it: the way back is offered (7.6), to the
    // activity it was in.
    if (inDrawer) markReturn(ui.viewBot)
    ui.setViewBot(primary ? null : bot)
    ui.showConversation()
    ui.setPendingJump({ bot, row: rowId })
    if (inDrawer) ui.setAuxOpen(false)
  }
}

/** What a row unfolds to (C3), in a column of labels and what they say:
 *  who ran its work, on what and where; what the work was handed (the
 *  owner's words, the notes); the whole of an error; how often its
 *  assistant answered for the owner; its matter's own words and what is
 *  done once it is — and the other ways in (its reminder's card, its
 *  acceptance check's session, its board task), which go in its "More".
 *  Nothing to unfold: `info` null. */
function useDetails({
  row,
  today,
  item,
  dispatch,
  scope,
}: {
  row: ActivityRow
  today: TodayRow | null
  item: ItemInfo | null
  dispatch: DispatchInfo | null
  scope: RowScope
}): { info: ReactNode; links: ReactNode[] } {
  const t = useTranslations("PersonalAgent")
  const tf = useTranslations("PersonalAgent.feed")
  const meta = useWorkMeta()
  const openWork = useOpenWork()
  const jumpTo = useJumpTo(scope.inDrawer)
  const rows: ReactNode[] = []
  const lines: ReactNode[] = []
  if (dispatch) {
    const who = meta({
      mode: dispatch.mode,
      folder: dispatch.folder_name,
    })
    const agent = dispatch.work.agent_type
    if (who || agent) {
      rows.push(
        <LabeledRow key="ran" label={tf("detailsRan")}>
          <span
            className="inline-flex max-w-full min-w-0 flex-wrap items-center gap-x-1.5 leading-5 text-foreground/85"
            data-pa-row-ran
          >
            {agent ? (
              <span
                className="inline-flex min-w-0 items-center gap-1"
                data-pa-work-agent
              >
                <AgentIcon agentType={agent} className="size-3.5 shrink-0" />
                <span className="truncate">
                  {getAgentLabel(agent) ?? agent}
                </span>
              </span>
            ) : null}
            {agent && who ? (
              <span aria-hidden className="text-muted-foreground">
                ·
              </span>
            ) : null}
            {who ? <span className="min-w-0">{who}</span> : null}
          </span>
        </LabeledRow>
      )
    }
    if (dispatch.handoff) {
      rows.push(
        <HandoffSummary key="handoff" handoff={dispatch.handoff} inRows />
      )
    }
    if (dispatch.state === "failed" && dispatch.error?.trim()) {
      rows.push(
        <LabeledRow key="error" label={tf("detailsError")}>
          <p
            className="font-mono leading-5 break-words whitespace-pre-wrap text-red-700 dark:text-red-300"
            data-pa-row-error
          >
            {dispatch.error.trim()}
          </p>
        </LabeledRow>
      )
    }
    if (dispatch.answered_for_you > 0) {
      lines.push(
        <AnsweredForYou key="answered" count={dispatch.answered_for_you} />
      )
    }
  }
  if (item) {
    const summary = item.summary.trim()
    const title = today?.title.trim() ?? dispatch?.title.trim()
    if (summary && title && summary !== title) {
      lines.push(
        <p key="summary" className="break-words text-foreground/85">
          {summary}
        </p>
      )
    }
    // What happens once it is done: a reminder's, a follow-up's — not
    // handed-out work's, which its assistant is told itself (B5).
    if (item.kind !== "dispatch" && item.on_done) {
      lines.push(
        <p key="on-done" data-pa-item-on-done>
          {t("items.onDone", { text: item.on_done })}
        </p>
      )
    }
  }
  const links: ReactNode[] = []
  const bot = row.bot_id
  // Its reminder's card: from another day's firing, or today's — not a
  // matter coming up, whose row is the message it came from.
  const card =
    row.card_row_id ?? (today?.kind === "reminder" ? today.row_id : null)
  // The row opens the message its matter came from; its reminder's card
  // here (C1): both ways in.
  if (bot != null && card != null) {
    links.push(
      <Button
        key="reminder"
        size="xs"
        variant="ghost"
        onClick={() => jumpTo(bot, card)}
        data-pa-row-link="reminder"
      >
        <Bell aria-hidden />
        {tf("viewReminder")}
      </Button>
    )
  }
  if (today?.check_dispatch_id != null) {
    const info = scope.dispatches.find((d) => d.id === today.check_dispatch_id)
    const target = workTargetOf(info)
    if (info && canOpenWork(target)) {
      links.push(
        <Button
          key="check"
          size="xs"
          variant="ghost"
          onClick={() => openWork(target)}
          data-pa-row-link="check"
        >
          <ClipboardCheck aria-hidden />
          {tf("viewCheck")}
        </Button>
      )
    }
  }
  if (today?.kind === "acceptance" && today.task_id != null && scope.openTask) {
    const id = today.task_id
    const open = scope.openTask
    links.push(
      <Button
        key="task"
        size="xs"
        variant="ghost"
        onClick={() => open(id)}
        data-pa-row-link="task"
      >
        <SquareKanban aria-hidden />
        {tf("openTask")}
      </Button>
    )
  }
  const info =
    rows.length > 0 || lines.length > 0 ? (
      <div
        className="flex min-w-0 flex-col gap-1.5 text-xs leading-5 text-muted-foreground"
        data-pa-row-details
      >
        {rows.length > 0 ? <LabeledRows>{rows}</LabeledRows> : null}
        {lines}
      </div>
    ) : null
  return { info, links }
}

/** One row of the activity, as what it is. */
export function ActivityRowView({
  row,
  group,
  scope,
  flash,
}: {
  row: ActivityRow
  group: ActivityGroup
  scope: RowScope
  /** Just brought into view: marked for a moment. */
  flash: boolean
}) {
  const open = usePersonalAgentUi((s) => s.activityOpen[row.thing] ?? false)
  const setOpen = usePersonalAgentUi((s) => s.setActivityOpen)
  const onOpenChange = (o: boolean) => setOpen(row.thing, o)
  if (row.routine) {
    return (
      <RoutineRow r={row.routine} readOnly={scope.readOnly} flash={flash} />
    )
  }
  return (
    <ThingRow
      row={row}
      group={group}
      scope={scope}
      open={open}
      onOpenChange={onOpenChange}
      flash={flash}
    />
  )
}

function ThingRow({
  row,
  group,
  scope,
  open,
  onOpenChange,
  flash,
}: {
  row: ActivityRow
  group: ActivityGroup
  scope: RowScope
  open: boolean
  onOpenChange: (open: boolean) => void
  flash: boolean
}) {
  const today = row.today
  const item = row.item
  const dispatchId = today?.dispatch_id ?? item?.dispatch_id ?? null
  const dispatch =
    dispatchId != null
      ? (scope.dispatches.find((d) => d.id === dispatchId) ?? null)
      : null
  const own = useDetails({ row, today, item, dispatch, scope })
  const folded = useFolded(row, scope)
  const details =
    own.info != null || folded.details != null ? (
      <div className="flex min-w-0 flex-col gap-3">
        {own.info}
        {folded.details}
      </div>
    ) : null
  // Its "More", opened from its button or a right click on it.
  const menuRef = useRef<RowMenuHandle>(null)
  // Its own buttons first (6.5), then its matter's — only when it has
  // any: a card with no buttons has no row of them. What it asks is
  // answered on it, not in its "More".
  const { ask, acts } = useRowActs(row, scope, dispatch, group)
  const matterActs =
    item && !scope.readOnly && hasItemActions(item, dispatch) ? (
      <MatterActions
        row={row}
        item={item}
        group={group}
        dispatch={dispatch}
        now={scope.now}
        inDrawer={scope.inDrawer}
        mode={scope.mode}
        list={scope.list}
      />
    ) : null
  const actions =
    acts != null || matterActs != null ? (
      <>
        {acts}
        {matterActs}
      </>
    ) : undefined
  // A row with more to it unfolds where it is pressed; what it opens — its
  // session, its task — is in its "More" (`finish`).
  const tf = useTranslations("PersonalAgent.feed")
  const toggle = details ? () => onOpenChange(!open) : null
  // What unfolds, by what the row is: the work handed out, or the matter.
  const toggleLabel = dispatch
    ? open
      ? tf("foldWhat.work")
      : tf("unfoldWhat.work")
    : item
      ? open
        ? tf("foldWhat.matter")
        : tf("unfoldWhat.matter")
      : open
        ? tf("fold")
        : tf("unfold")
  // What waits on the owner can be let go of here, as it stands (its
  // [Ignore]); nothing else is.
  const dismiss =
    group === "needs" &&
    !scope.readOnly &&
    scope.mode === "v2" &&
    row.dismiss ? (
      <DismissButton row={row} scope={scope} group={group} labeled />
    ) : null
  const props = {
    open: open && details != null,
    details,
    flash,
    dispatch,
    dismiss,
    toggle,
    toggleLabel,
  }
  const shell = {
    ...props,
    row,
    scope,
    actions,
    ask,
    menuRef,
    // The other ways in: in its "More" whether or not it can be acted on
    // from here.
    links: own.links,
    notes: folded.notes,
  }
  if (today?.kind === "matter_closed")
    return <MatterClosedShell {...shell} today={today} />
  if (today) return <TodayRowShell {...shell} today={today} group={group} />
  if (item && dispatch) return <DispatchRowShell {...shell} item={item} />
  if (item) return <ItemRowShell {...shell} item={item} />
  return null
}

/** What every row adds to its own: its task's strip, what it unfolds to
 *  at its foot, its key and its mark — and its "More" at its end, which
 *  holds what is done with it: what it opens, its details shown or hidden,
 *  its buttons, [Stop], [Ignore]. What it asks stays on it, answered in
 *  place. */
function finish(
  props: PanelItemProps,
  {
    row,
    open,
    details,
    flash,
    dispatch,
    scope,
    notes,
    dismiss,
    toggle,
    toggleLabel,
    ask,
    menuRef,
    links,
  }: {
    row: ActivityRow
    open: boolean
    details: ReactNode
    /** Unfolds or folds it: what pressing it does, when it has more to it. */
    toggle: (() => void) | null
    toggleLabel: string
    flash: boolean
    dispatch: DispatchInfo | null
    scope: RowScope
    notes: ReactNode[]
    dismiss: ReactNode
    /** What it asks, answered on it. */
    ask: ReactNode
    menuRef: RefObject<RowMenuHandle | null>
    /** Its other ways in (its reminder's card, its check's session). */
    links: ReactNode[]
  },
  /** What it opens, when it does: what its "More" calls the way there. */
  openWhat?: OpenWhat
): PanelItemProps {
  // The five groups (5.2): only a row under way is stopped, by what it
  // says stops it — its work, the board's task, its assistant's turn;
  // nothing else has [Stop] (a task queued to merge is not to be canceled
  // from here).
  const v2 = scope.mode === "v2"
  const rowStop = v2 && row.stop != null
  // An older codeg's: [Stop] for any work while it moves — a chat or a
  // session too.
  const stoppable = !v2 && workStoppable(dispatch, scope.readOnly)
  const strip = dispatch?.task ? (
    <TaskStrip
      d={dispatch}
      compact
      bot={row.bot_id}
      stop={false}
      viewPr={false}
      from="activity"
    />
  ) : null
  // Its pull request, in its "More" with the rest.
  const prUrl = dispatch?.task?.pr_url ?? null
  const viewPr = prUrl ? <ViewPrButton url={prUrl} /> : null
  const stop = rowStop ? (
    <RowStopButton
      row={row}
      dispatches={scope.dispatches}
      readOnly={scope.readOnly}
      cancelTask={scope.cancelTask}
    />
  ) : dispatch && stoppable ? (
    <WorkStopButton d={dispatch} bot={row.bot_id} from="activity" />
  ) : null
  // Why it is where it is (5.2): its chip, over what its row says of
  // itself.
  const chip =
    scope.mode === "v2" && row.why ? <WhyChip why={row.why} /> : props.chip
  // Pressed, it unfolds in place when it has more to it, else opens what
  // it opens; both are in its "More" too.
  const opens = props.onOpen ?? null
  const menu =
    opens ||
    toggle ||
    props.actions != null ||
    links.length > 0 ||
    viewPr ||
    stop ||
    props.action != null ||
    dismiss != null ? (
      <RowMenu
        ref={menuRef}
        open={opens}
        openWhat={openWhat}
        openLabel={props.openLabel}
        toggle={toggle}
        toggleLabel={toggleLabel}
        expanded={open}
        dismiss={dismiss}
      >
        {viewPr}
        {links}
        {props.actions}
        {stop}
        {props.action}
      </RowMenu>
    ) : null
  return {
    ...props,
    onOpen: toggle ?? opens,
    expanded: toggle ? open : undefined,
    openLabel: toggle ? toggleLabel : props.openLabel,
    chip,
    actions: ask ?? undefined,
    action: undefined,
    dismiss: undefined,
    unfold: undefined,
    menu,
    // A right click on it opens its "More" where it was pressed — but on
    // what has a menu of its own, a link, words being typed, or words
    // picked out to copy.
    onContextMenu: menu
      ? (e: React.MouseEvent) => {
          if (e.defaultPrevented) return
          const at = e.target as Element
          if (at.closest("a[href], input, textarea, [contenteditable=true]"))
            return
          const picked = window.getSelection()
          if (picked && !picked.isCollapsed && picked.toString().trim()) return
          e.preventDefault()
          menuRef.current?.openAt(e.clientX, e.clientY)
        }
      : undefined,
    notes: notes.length > 0 ? [...(props.notes ?? []), ...notes] : props.notes,
    details: open ? details : undefined,
    extra: strip ?? undefined,
    className: cn(
      "scroll-mt-12 transition-colors",
      flash && "bg-primary/10",
      props.className
    ),
    "data-pa-activity-row": row.key,
  } as PanelItemProps
}

interface ShellProps {
  row: ActivityRow
  scope: RowScope
  actions: ReactNode | undefined
  open: boolean
  details: ReactNode
  flash: boolean
  dispatch: DispatchInfo | null
  notes: ReactNode[]
  dismiss: ReactNode
  toggle: (() => void) | null
  toggleLabel: string
  ask: ReactNode
  menuRef: RefObject<RowMenuHandle | null>
  links: ReactNode[]
}

/** The rows of its chain a row stands for (`folded`): a message its sender
 *  waits on an answer to while the receiver does this work for it — said
 *  on a line of the work's row ("糯米在等研发工程师回复 · 已等 3 小时"),
 *  what was written and the message's own buttons where the row unfolds:
 *  [Not needed] there takes the message back, not the work. */
function useFolded(
  row: ActivityRow,
  scope: RowScope
): { notes: ReactNode[]; details: ReactNode } {
  const matterLine = useMatterLine()
  const matterTitle = useMatterTitle()
  const subs = (row.folded ?? []).filter(
    (r): r is ActivityRow & { item: ItemInfo } => r.item != null
  )
  if (subs.length === 0) return { notes: [], details: null }
  const notes = subs.map((sub) => (
    <span
      key={sub.key}
      className="flex min-w-0 items-center gap-1.5"
      data-pa-row-folded-line={sub.key}
    >
      <MessagesSquare aria-hidden className="size-3.5 shrink-0 opacity-70" />
      <span className="min-w-0 truncate">
        {matterLine(sub, sub.item, scope.now).meta}
      </span>
    </span>
  ))
  const details = subs.map((sub) => (
    <div
      key={sub.key}
      className="flex min-w-0 flex-col gap-2 text-xs leading-5 text-muted-foreground"
      data-pa-row-folded={sub.key}
    >
      <p className="line-clamp-4 border-s-2 border-border ps-2 break-words whitespace-pre-line">
        {matterTitle(sub.item)}
      </p>
      {!scope.readOnly && hasItemActions(sub.item, null) ? (
        <div className="flex flex-wrap items-center gap-2">
          <MatterActions
            row={sub}
            item={sub.item}
            group={scope.mode === "v2" ? "watch" : "watching"}
            dispatch={null}
            now={scope.now}
            inDrawer={scope.inDrawer}
            mode={scope.mode}
            list={scope.list}
          />
        </div>
      ) : null}
    </div>
  ))
  return { notes, details }
}

/** "Today"'s row of it, the matter's buttons and due line on it — opening,
 *  as the matter did, the message it came from. A matter's row says who
 *  has it and how long, as its own row would. */
function TodayRowShell({
  today,
  group,
  ...p
}: ShellProps & { today: TodayRow; group: ActivityGroup }) {
  const matterTitle = useMatterTitle()
  const matterLine = useMatterLine()
  const jumpTo = useJumpTo(p.scope.inDrawer)
  const item = p.row.item
  const bot = p.row.bot_id
  const matter = item && item.kind !== "dispatch" ? item : null
  const origin = matter ? matter.origin_timeline_id : null
  const ladder = p.dispatch?.ladder ?? null
  // Opening it opens the message its matter came from, else its own place.
  const opens =
    origin != null && bot != null
      ? { run: () => jumpTo(bot, origin), what: "message" as const }
      : p.scope.opener(today)
  const props = useTodayRowProps({
    row: today,
    waiting: group === "needs",
    now: p.scope.now,
    onOpen: opens?.run ?? null,
    readOnly: p.scope.readOnly,
    actions: p.actions,
    // Its work's rung says where it stands: the row's own word for it
    // would say it again, or otherwise.
    chipSaysState: ladder != null,
    // The chip it shows: its rung's, unless why it is where it is.
    chipRung: p.scope.mode === "v2" && p.row.why ? null : ladder,
    landsHere: landingTask(p.row, p.scope) != null,
  })
  const line = matter ? matterLine(p.row, matter, p.scope.now) : null
  // Its matter's words as its title: codeg's in the page's language.
  const title =
    item && today.title.trim() === item.summary.trim()
      ? matterTitle(item)
      : props.title
  // Where its work stands on the ladder, as its card said it (a pull
  // request stuck on a conflict, not just "finished").
  const chip =
    props.chip ?? (ladder ? <LadderChip ladder={ladder} /> : undefined)
  const shown: PanelItemProps = line
    ? {
        ...props,
        title,
        chip,
        meta: line.meta,
        time: undefined,
        callout: line.callout ?? props.callout,
      }
    : { ...props, title, chip }
  return <PanelItem {...finish(shown, p, opens?.what)} />
}

/** A matter's line under its title (C1): who has it, whether it waits on
 *  the owner, and how long — "阿福在等研发回复 · 已等 3 分钟" — and, for a
 *  question whose answer's turn did not finish, the box that says so. */
function useMatterLine(): (
  row: ActivityRow,
  item: ItemInfo,
  now: number
) => { meta: string; callout: PanelItemProps["callout"] } {
  const t = useTranslations("PersonalAgent.matter.meta")
  const tw = useActivityTranslate()
  const locale = useLocale()
  const nameOf = useRowBotName()
  const waited = useWaited()
  const waitedFor = useWaitedFor()
  const when = useWhen()
  const whenIn = useWhenInSentence()
  return (row, item, now) => {
    const name = nameOf(row.bot_id)
    const wait = waited(item.created_at, now)
    // For "waiting {wait}": a length of time, never "just now".
    const waitFor = waitedFor(item.created_at, now)
    const plain = (meta: string) => ({ meta, callout: null })
    if (item.kind === "when_mentioned" && item.mention) {
      const m = item.mention
      return plain(
        t("mention", {
          name,
          words: m.keywords.map((k) => `“${k}”`).join(tw("due.repeat.sep")),
          times: m.times,
          max: m.max_times,
          until: new Date(m.expires_at).toLocaleDateString(locale, {
            month: "short",
            day: "numeric",
          }),
        })
      )
    }
    if (item.kind === "message") {
      return plain(
        t("message", { name, peer: peerName(item) || t("someone"), wait })
      )
    }
    if (item.kind === "question") {
      if (item.answer_state === "linked" && item.waits_for === "agent")
        return plain(t("answered", { name }))
      if (item.answer_state === "interrupted")
        return {
          meta: t("asked", { name }),
          callout: { tone: "wait", text: t("interrupted", { name }) },
        }
    }
    if (item.due_at && timeAhead(item, now)) {
      const at = whenIn(item.due_at)
      if (item.repeat) {
        const rule = repeatText(tw, item.repeat, now, locale)
        return plain(t("repeats", { name, rule, when: at }))
      }
      return plain(
        item.at_due === "act"
          ? t("willDo", { name, when: at })
          : t("willRemind", { name, when: at })
      )
    }
    if (item.due_at && item.waits_for === "owner") {
      const late = (now - Date.parse(item.due_at)) / 1000
      const at = when(item.due_at)
      return plain(
        late >= 60
          ? t("remindsLate", { name, when: at, late: waited(item.due_at, now) })
          : t("reminds", { name, when: at })
      )
    }
    if (item.waits_for === "time" && !item.due_at) return plain(t("setAside"))
    switch (item.waits_for) {
      case "agent":
        return plain(t("following", { name, wait: waitFor }))
      case "external":
        return plain(t("external", { name, wait }))
      default:
        return plain(
          item.kind === "question"
            ? t("asks", { name, wait: waitFor })
            : t("needsYou", { name, wait: waitFor })
        )
    }
  }
}

/** Handed-out work's line under its title: whose, on the primary's page. */
function useWorkLine(): (row: ActivityRow) => string {
  const nameOf = useRowBotName()
  return (row) => nameOf(row.bot_id)
}

/** Handed-out work with no row of "today": who runs it, where it stands. */
function DispatchRowShell({ item, ...p }: ShellProps & { item: ItemInfo }) {
  const t = useTranslations("PersonalAgent")
  const openWork = useOpenWork()
  const workLine = useWorkLine()
  const d = p.dispatch!
  const target = workTargetOf(d)
  const canOpen = canOpenWork(target)
  const error = d.state === "failed" ? d.error?.trim().split("\n")[0] : null
  void item
  const props: PanelItemProps = {
    media: <WorkGlyph mode={d.mode} size={ROW_AVATAR_SIZE} />,
    title: d.title,
    time: formatRelative(d.updated_at, p.scope.now),
    chip: <LadderChip ladder={d.ladder ?? null} />,
    meta: workLine(p.row) || undefined,
    // Why it failed, its first line; the whole of it unfolded.
    callout: error ? { tone: "error", mono: true, text: error } : null,
    onOpen: canOpen ? () => openWork(target) : null,
    openLabel: canOpen ? t("timeline.viewSession") : undefined,
    actions: p.actions,
  }
  return <PanelItem {...finish(props, p, "work")} />
}

/** The icon of a matter's kind, its kind's name for whoever cannot see it
 *  (not in its words: the line says who has it, not what kind it is). */
function MatterIcon({ kind }: { kind: ItemKind }) {
  const t = useTranslations("PersonalAgent.items.kind")
  const Icon = kind === "dispatch" ? ListTodo : (KIND_ICON[kind] ?? ListTodo)
  return (
    <span role="img" aria-label={t(kind)} title={t(kind)} className="contents">
      <PanelIcon icon={Icon} />
    </span>
  )
}

/** A reminder, a follow-up, a question: its kind's icon, who has it and
 *  how long, and the way to the message it came from. */
function ItemRowShell({ item, ...p }: ShellProps & { item: ItemInfo }) {
  const t = useTranslations("PersonalAgent")
  const td = useTranslations("PersonalAgent.detail.item")
  const matterLine = useMatterLine()
  const jumpTo = useJumpTo(p.scope.inDrawer)
  const matterTitle = useMatterTitle()
  const origin = item.origin_timeline_id
  const bot = p.row.bot_id
  const line = matterLine(p.row, item, p.scope.now)
  const props: PanelItemProps = {
    media: <MatterIcon kind={item.kind} />,
    title: matterTitle(item),
    chip:
      item.at_due === "act" && item.due_at ? (
        <span
          className="shrink-0 rounded-full bg-muted px-1.5 py-px text-[0.625rem] leading-4 text-muted-foreground"
          data-pa-item-at-due="act"
        >
          {td("act")}
        </span>
      ) : undefined,
    meta: line.meta,
    callout: line.callout,
    onOpen: origin != null && bot != null ? () => jumpTo(bot, origin) : null,
    openLabel: origin != null ? t("matters.origin") : undefined,
    actions: p.actions,
  }
  return <PanelItem {...finish(props, p, "message")} />
}

/** A matter settled today (C1, "done today"): what it was, who settled it
 *  and how — and, the owner's act on the panel, [Undo] while it can be. */
function MatterClosedShell({ today, ...p }: ShellProps & { today: TodayRow }) {
  const t = useTranslations("PersonalAgent.matter")
  const tt = useTranslations("PersonalAgent.today")
  const locale = useLocale()
  const nameOf = useRowBotName()
  const undoMatter = useUndoMatter()
  const jumpTo = useJumpTo(p.scope.inDrawer)
  const [acting, setActing] = useState(false)
  // Taken back, [Undo] stays off until the row is read again without that
  // undo (or goes: the matter is open again).
  const settle = useActSettle(
    `today:${today.key}`,
    String(today.matter_undo ?? "")
  )
  const bot = today.bot_id
  const name = nameOf(bot)
  const peer = today.peer?.name?.trim() || t("meta.someone")
  const time = new Date(today.at).toLocaleTimeString(locale, {
    hour: "2-digit",
    minute: "2-digit",
  })
  const by = today.closed_by
  const how = today.closed_how
  const kind = (today.state ?? "reminder") as ItemKind
  const key = ((): string => {
    // Given up because its work was stopped.
    if (how === "stopped") return by === "agent" ? "agentStopped" : "stopped"
    // Work that failed, dropped by the owner: given up on.
    if (kind === "dispatch" && by === "owner" && how === "dropped")
      return "givenUp"
    if (by === "owner") {
      if (how === "skipped") return "skippedLast"
      if (how === "withdrawn") return "withdrawn"
      if (how === "stopped_waiting") return "stoppedWaiting"
      if (how === "dropped") return "dropped"
      return "done"
    }
    if (by === "agent") return how === "dropped" ? "agentDropped" : "agentDone"
    switch (how) {
      case "answered":
        return "answered"
      case "replied":
        return "replied"
      case "gone":
        return "gone"
      case "plan_canceled":
        return "planCanceled"
      case "used_up":
        return "usedUp"
      case "expired":
        return "expired"
      default:
        return "ended"
    }
  })()
  const title =
    kind === "message"
      ? (messageWords(today)?.text ?? today.title)
      : today.title
  const undo = today.matter_undo
  const itemId = today.item_id
  // Taking back a skip says so, as the toast's [Undo] does.
  const undoneWords = how === "skipped" ? t("toast.undoneSkip") : undefined
  const action =
    !p.scope.readOnly && undo != null && itemId != null ? (
      <Button
        size="xs"
        variant="outline"
        disabled={acting || settle.waiting}
        onClick={() => {
          setActing(true)
          void undoMatter(bot, itemId, undo, undoneWords)
            .then((done) => {
              if (done) settle.waitFor({ differs: String(undo) })
            })
            .finally(() => setActing(false))
        }}
        data-pa-today-act="matter-undo"
      >
        <Undo2 aria-hidden />
        {tt("undo")}
      </Button>
    ) : null
  const target = today.row_id
  const props: PanelItemProps = {
    media: <MatterIcon kind={kind} />,
    title,
    meta: t(`closed.${key}` as "closed.done", { name, peer, time }),
    onOpen: target != null && bot != null ? () => jumpTo(bot, target) : null,
    openLabel: target != null ? tt("open") : undefined,
    action,
    "data-pa-today-row": today.kind,
  } as PanelItemProps
  return <PanelItem {...finish(props, p, "message")} />
}
