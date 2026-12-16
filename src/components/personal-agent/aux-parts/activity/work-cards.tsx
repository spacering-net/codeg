"use client"

/** The activity's cards (C1, C3): one for each thing — "today"'s row of it,
 *  the matter it stands for, or a routine — all drawn the same way
 *  (`ActivityCard`): its title, and under it a line of badges — whose it
 *  is (its assistant's face before its name), from where, where it
 *  stands, when; one state box — a phrase on where it stands, what went
 *  wrong or why it waits, what it asks, where its work lives; a row of
 *  buttons under it — what moves it on (what it asks answered first), and
 *  a round "More" at its end holding the rest: its details shown or
 *  hidden, what it opens, what ends it, [Ignore]; and its details, shown,
 *  under the row. */

import { useRef, useState, type ReactNode, type RefObject } from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  Bell,
  ClipboardCheck,
  ChevronDown,
  ChevronUp,
  CirclePause,
  CircleSlash,
  Folder,
  GitPullRequest,
  GitPullRequestClosed,
  HelpCircle,
  MessagesSquare,
  SquareKanban,
  Undo2,
  User,
  type LucideIcon,
} from "lucide-react"
import { AgentIcon } from "@/components/agent-icon"
import { formatRelative } from "@/components/conversations/sidebar-conversation-grouping"
import { PlainTextWithBadges } from "@/components/message/plain-text-with-badges"
import { Button } from "@/components/ui/button"
import type { TaskActionHandlers } from "@/components/tasks/task-actions"
import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import type {
  ActivityRow,
  BotColor,
  DispatchInfo,
  ItemInfo,
  ItemKind,
  Ladder,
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

import { BotAvatar, faceColorOf } from "../../bot-avatar"
import { isFaceColor } from "../../bot-shapes"
import { RoutineRow } from "../../routines-section"
import {
  canOpenWork,
  useBotName,
  useOpenWork,
  useWorkMeta,
  workTargetOf,
} from "../../shared"
import { useActivityTranslate } from "../../activity-text"
import { repeatText } from "../../due-text"
import {
  LadderChip,
  ladderPillTone,
  MOVING_LADDERS,
  TaskFacts,
  taskFactsShow,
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
import { StatusPill } from "../kit/status-pill"
import {
  ActivityCard,
  DetailCode,
  DetailSection,
  Fact,
  FactLine,
  type ActivityCardProps,
  type CardDetails,
  type CardState,
  type CardTag,
  type StateTone,
} from "./activity-card"
import {
  hasItemActions,
  MatterActions,
  matterLines,
  timeAhead,
  useRowBotName,
  useUndoMatter,
} from "./matter-actions"
import { useActSettle } from "./act-settle"
import { landingTask, useRowActs } from "./row-acts"
import type { RowAskParts } from "./row-ask"
import { DismissButton } from "./row-dismiss"
import { OpenButton, type RowMenuHandle, type RowMenuProps } from "./row-menu"
import {
  RowStopButton,
  WHY_TONE,
  WhyChip,
  whyMoves,
  whySaysTime,
} from "./row-why"

/** A piece of work's glyph leading a row, in px at 100% zoom: as a kind's
 *  icon tile. */
export const ROW_AVATAR_SIZE = 24

/** The face of the assistant a card is of, before its name in its badge
 *  under the title, in px at 100% zoom. */
const BADGE_SIZE = 14

/** Rungs whose word says more in a colour or an icon of its own than in
 *  its box's tone: work set aside or a pull request closed red, as a
 *  routine paused; work canceled its own icon. */
const LADDER_MARK: Partial<Record<Ladder, CardState["mark"]>> = {
  paused: { tone: "red", icon: CirclePause },
  pr_closed: { tone: "red", icon: GitPullRequestClosed },
  canceled: { icon: CircleSlash },
  // Its task's record is damaged: the state is unknown, not a verdict.
  unknown: { tone: "amber", icon: HelpCircle },
}

/** A group's tone, for a card that says nothing of its own of where it
 *  stands: waiting on the owner amber, under way sky, done green. */
const GROUP_TONE: Record<ActivityGroup, StateTone> = {
  needs: "amber",
  running: "sky",
  watch: "muted",
  watching: "sky",
  next: "muted",
  done: "green",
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

/** The assistant a card is of: its face, before its name. */
function RowBadge({ bot }: { bot: number }) {
  const entries = useRoster()
  const botName = useBotName()
  const entry = entries?.find((e) => e.id === bot)
  return (
    <BotAvatar
      avatar={entry?.avatar}
      name={botName(entry ?? { id: bot, kind: "worker" })}
      size={BADGE_SIZE}
    />
  )
}

/** The owner's words a piece of work was handed, as their message showed
 *  them (what they @-mentioned a badge): cut at six lines until asked for
 *  all. */
function OwnerWords({ text }: { text: string }) {
  const t = useTranslations("PersonalAgent.event")
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(text)
  return (
    <div className="flex min-w-0 flex-col items-start gap-1">
      <div
        ref={contentRef}
        id={contentId}
        data-pa-owner-words
        className={cn(
          "min-w-0 self-stretch",
          !expanded && "max-h-[6.75rem] overflow-hidden",
          !expanded && isOverflowing && "collapsed-content-fade"
        )}
      >
        <PlainTextWithBadges text={text} />
      </div>
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          className="inline-flex items-center gap-0.5 rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          {expanded ? t("less") : t("more")}
          {expanded ? (
            <ChevronUp className="size-3.5" aria-hidden />
          ) : (
            <ChevronDown className="size-3.5" aria-hidden />
          )}
        </button>
      ) : null}
    </div>
  )
}

/** What a card's details hold (C3), a section each: who ran its work, on
 *  what and where; what the work was handed (the owner's words, the
 *  notes, whether an update is still on its way); the whole of an error;
 *  how often its assistant answered for the owner; its matter's own words
 *  and what is done once it is — and the other ways in (its reminder's
 *  card, its acceptance check's session, its board task), which go in its
 *  "More". */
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
}): { sections: ReactNode[]; links: ReactNode[] } {
  const t = useTranslations("PersonalAgent")
  const tf = useTranslations("PersonalAgent.feed")
  const meta = useWorkMeta()
  const openWork = useOpenWork()
  const jumpTo = useJumpTo(scope.inDrawer)
  const sections: ReactNode[] = []
  if (dispatch) {
    const who = meta({
      mode: dispatch.mode,
      folder: dispatch.folder_name,
    })
    const agent = dispatch.work.agent_type
    if (who || agent) {
      sections.push(
        <DetailSection key="ran" label={tf("detailsRan")}>
          <span
            className="inline-flex max-w-full min-w-0 flex-wrap items-center gap-x-1.5"
            data-pa-row-ran
          >
            {agent ? (
              <span
                className="inline-flex min-w-0 items-center gap-1.5"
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
        </DetailSection>
      )
    }
    const handoff = dispatch.handoff
    const owner = handoff?.owner_excerpt?.trim() ?? ""
    const notes = handoff?.notes?.trim() ?? ""
    if (owner) {
      sections.push(
        <DetailSection
          key="owner"
          label={t("dispatchCard.ownerWords")}
          data-pa-handoff
        >
          <OwnerWords text={owner} />
        </DetailSection>
      )
    }
    if (notes) {
      sections.push(
        <DetailSection key="notes" label={t("dispatchCard.notes")}>
          <p
            data-pa-handoff-notes
            className="break-words whitespace-pre-line text-foreground/85"
          >
            {notes}
          </p>
        </DetailSection>
      )
    }
    if (handoff?.pending) {
      sections.push(
        <DetailSection
          key="pending"
          label={
            <span
              className="text-amber-700 dark:text-amber-300"
              data-pa-handoff-pending
            >
              {t("dispatchCard.handoffPending")}
            </span>
          }
        />
      )
    }
    if (dispatch.state === "failed" && dispatch.error?.trim()) {
      sections.push(
        <DetailSection key="error" label={tf("detailsError")}>
          <DetailCode data-pa-row-error>{dispatch.error.trim()}</DetailCode>
        </DetailSection>
      )
    }
    if (dispatch.answered_for_you > 0) {
      sections.push(
        <DetailSection
          key="answered"
          label={t("ask.answeredForYou", { count: dispatch.answered_for_you })}
          data-pa-answered-for-you={dispatch.answered_for_you}
        />
      )
    }
  }
  if (item) {
    const summary = item.summary.trim()
    const title = today?.title.trim() ?? dispatch?.title.trim()
    if (summary && title && summary !== title) {
      sections.push(
        <DetailSection key="summary" label={tf("detailsMatter")}>
          <p className="break-words whitespace-pre-line">{summary}</p>
        </DetailSection>
      )
    }
    // What happens once it is done: a reminder's, a follow-up's — not
    // handed-out work's, which its assistant is told itself (B5).
    if (item.kind !== "dispatch" && item.on_done) {
      sections.push(
        <DetailSection
          key="on-done"
          label={tf("detailsOnDone")}
          data-pa-item-on-done
        >
          <p className="break-words whitespace-pre-line">{item.on_done}</p>
        </DetailSection>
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
        {tf("views.reminder")}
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
          {tf("views.check")}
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
        {tf("openWhat.task")}
      </Button>
    )
  }
  return { sections, links }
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
  const tf = useTranslations("PersonalAgent.feed")
  const today = row.today
  const item = row.item
  const dispatchId = today?.dispatch_id ?? item?.dispatch_id ?? null
  const dispatch =
    dispatchId != null
      ? (scope.dispatches.find((d) => d.id === dispatchId) ?? null)
      : null
  const own = useDetails({ row, today, item, dispatch, scope })
  const folded = useFolded(row, scope)
  const sections = [...own.sections, ...folded.sections]
  // Its "More", opened from its button or a right click on it.
  const menuRef = useRef<RowMenuHandle>(null)
  // Its own buttons first (6.5), then its matter's — what moves it on on
  // its card's row, what ends it in its "More"'s red part. What it asks is
  // answered on the row before them.
  const { ask, acts, views } = useRowActs(row, scope, dispatch, group)
  const settles = item && !scope.readOnly && hasItemActions(item, dispatch)
  // Which parts its matter has buttons in: one with none drawn not at all
  // (a row with nothing moving it on has what it opens there instead).
  const matterParts = settles
    ? matterLines(row, item, group, dispatch, scope.mode, scope.now)
    : []
  const matter = (part: "acts" | "ends") =>
    item && matterParts.some((l) => l.end === (part === "ends")) ? (
      <MatterActions
        row={row}
        item={item}
        group={group}
        dispatch={dispatch}
        now={scope.now}
        inDrawer={scope.inDrawer}
        mode={scope.mode}
        list={scope.list}
        part={part}
      />
    ) : null
  const matterActs = matter("acts")
  const actions =
    acts != null || matterActs != null ? (
      <>
        {acts}
        {matterActs}
      </>
    ) : undefined
  // What unfolds, by what the row is: the work handed out, or the matter.
  // Its name alone, open or not: the chevron after it says which.
  const label = tf(
    dispatch
      ? "detailsWhat.work"
      : item
        ? "detailsWhat.matter"
        : "detailsWhat.other"
  )
  const details: CardDetails | null =
    sections.length > 0
      ? {
          open,
          onToggle: () => onOpenChange(!open),
          label,
          body: sections,
        }
      : null
  // What waits on the owner can be let go of here, as it stands (its
  // [Ignore]); nothing else is.
  const dismiss =
    group === "needs" &&
    !scope.readOnly &&
    scope.mode === "v2" &&
    row.dismiss ? (
      <DismissButton row={row} scope={scope} group={group} labeled />
    ) : null
  const entries = useRoster()
  // Its assistant's colour; one codeg does not draw in, none.
  const painted =
    row.bot_id != null
      ? faceColorOf(entries?.find((e) => e.id === row.bot_id)?.avatar)
      : null
  const face = painted && isFaceColor(painted) ? painted : null
  // One of no assistant's (the owner's own board task): the personal
  // assistant's, for its main button.
  const home =
    row.bot_id == null
      ? faceColorOf(entries?.find((e) => e.kind === "primary")?.avatar)
      : null
  const homeFace = home && isFaceColor(home) ? home : null
  const shell: ShellProps = {
    row,
    group,
    scope,
    dispatch,
    acts: actions,
    ends: matter("ends"),
    ask,
    dismiss,
    details,
    facts: folded.facts,
    links: [...views, ...own.links],
    menuRef,
    flash,
    face,
    homeFace,
  }
  if (today?.kind === "matter_closed")
    return <MatterClosedShell {...shell} today={today} />
  if (today) return <TodayRowShell {...shell} today={today} />
  if (item && dispatch) return <DispatchRowShell {...shell} />
  if (item) return <ItemRowShell {...shell} item={item} />
  return null
}

/** What every row hands its card: who and what it is, what it holds, and
 *  what is done with it. */
interface ShellProps {
  row: ActivityRow
  group: ActivityGroup
  scope: RowScope
  /** The work it is of, as read. */
  dispatch: DispatchInfo | null
  /** What moves it on: its own buttons, its matter's. */
  acts: ReactNode | undefined
  /** What ends its matter. */
  ends: ReactNode
  /** What it asks (in its state box), and the buttons answering it (first
   *  on its row). */
  ask: RowAskParts | null
  dismiss: ReactNode
  details: CardDetails | null
  /** Its chain's lines (`useFolded`): facts of its own. */
  facts: ReactNode[]
  /** Its other ways in (its session, its pull request's page, its
   *  reminder's card, its check's session). */
  links: ReactNode[]
  menuRef: RefObject<RowMenuHandle | null>
  flash: boolean
  /** Its assistant's colour (its face's): its name's badge in it. */
  face: BotColor | null
  /** One of no assistant's: the personal assistant's colour, its main
   *  button in it. */
  homeFace: BotColor | null
}

/** What a kind of row says of itself, for its card. */
interface CardBase {
  title: ReactNode
  /** Under the title, each a badge: whose (its assistant's name, its face
   *  before it), from where (its project, its folder). */
  who?: string
  where?: string | null
  /** What it is, in whose place when no assistant has it (a board task
   *  of the owner's own): a badge before from where. */
  kind?: { icon: LucideIcon; label: string } | null
  /** Where it stands, unless its row says why it is where it is (5.2). */
  tone: StateTone
  live?: boolean
  word?: ReactNode
  what?: ReactNode
  time?: ReactNode
  /** Its time's timestamp, in full on its state's badge. */
  at?: string | null
  /** Its word's own colour and icon (`LADDER_MARK`). */
  mark?: CardState["mark"]
  say?: CardState["say"]
  notes?: ReactNode[]
  /** Facts of its own (a watched pull request's number). */
  facts?: ReactNode
  /** What it opens, and what that is. */
  onOpen?: (() => void) | null
  openWhat?: OpenWhat
  openLabel?: string
  /** What moves it on: its own and its row's. */
  acts?: ReactNode
  /** Its own data attributes. */
  data?: Record<string, string>
}

/** A row's card: its kind's words and what every row adds — its task's
 *  facts, what it asks, its details, its face, its "More" — and why it is
 *  where it is, over what it says of itself. */
function finish(base: CardBase, p: ShellProps): ActivityCardProps {
  const { row, scope, dispatch } = p
  // The five groups (5.2): only a row under way is stopped, by what it
  // says stops it — its work, the board's task, its assistant's turn;
  // nothing else has [Stop] (a task queued to merge is not to be canceled
  // from here).
  const v2 = scope.mode === "v2"
  const rowStop = v2 && row.stop != null
  // An older codeg's: [Stop] for any work while it moves — a chat or a
  // session too.
  const stoppable = !v2 && workStoppable(dispatch, scope.readOnly)
  const prUrl = dispatch?.task?.pr_url ?? null
  // Its task's pull request — not again when it is the one the row
  // watches and that has its own way in (`useRowActs`: not read only).
  const watchedPr = !scope.readOnly && v2 ? (row.pr?.url ?? null) : null
  const viewPr =
    prUrl && prUrl !== watchedPr ? (
      <ViewPrButton url={prUrl} open key="pr" />
    ) : null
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
  // Why it is where it is (5.2): its word, over what its row says.
  const why = v2 && row.why ? row.why : null
  // What moves it on, on its row: what it asks answered first.
  const answers = p.ask?.buttons ?? null
  const moves = answers != null || base.acts != null
  // Nothing moving it on: what it opens is its row's one button, not a
  // line of its "More" — else its first other way in.
  const opens = base.onOpen ?? null
  const openOnRow = opens != null && !moves
  const linkOnRow = !moves && !openOnRow && p.links.length > 0
  const links = linkOnRow ? p.links.slice(1) : p.links
  const acts = moves ? (
    <>
      {answers}
      {base.acts}
    </>
  ) : openOnRow ? (
    <OpenButton
      onRow
      open={opens}
      openWhat={base.openWhat}
      openLabel={base.openLabel}
    />
  ) : linkOnRow ? (
    p.links[0]
  ) : null
  const menuOpens = openOnRow ? null : opens
  const menu: Omit<RowMenuProps, "details"> | null =
    menuOpens ||
    links.length > 0 ||
    viewPr ||
    stop ||
    p.ends != null ||
    p.dismiss != null ||
    p.details != null
      ? {
          ref: p.menuRef,
          open: menuOpens,
          openWhat: base.openWhat,
          openLabel: base.openLabel,
          views:
            viewPr || links.length > 0 ? (
              <>
                {viewPr}
                {links}
              </>
            ) : null,
          ends:
            stop || p.ends != null ? (
              <>
                {stop}
                {p.ends}
              </>
            ) : null,
          dismiss: p.dismiss,
        }
      : null
  const facts = [
    dispatch && taskFactsShow(dispatch) ? (
      <TaskFacts key="task" d={dispatch} />
    ) : null,
    base.facts ?? null,
    ...p.facts,
  ].filter((f) => f != null)
  // Under its title: whose — its assistant's face, or a person's icon for
  // the owner's own — and from where.
  const tags: CardTag[] = []
  if (base.kind)
    tags.push({
      key: "kind",
      icon: base.kind.icon,
      label: base.kind.label,
      data: { "data-pa-card-kind": "" },
    })
  if (base.who)
    tags.push({
      key: "who",
      ...(row.bot_id != null
        ? { lead: <RowBadge bot={row.bot_id} /> }
        : { icon: User }),
      label: base.who,
      face: row.bot_id != null ? p.face : null,
      data: { "data-pa-card-who": "" },
    })
  if (base.where)
    tags.push({
      key: "where",
      icon: Folder,
      label: base.where,
      data: { "data-pa-card-where": "" },
    })
  return {
    title: base.title,
    tags,
    state: {
      tone: why ? WHY_TONE[why.kind] : base.tone,
      live: why ? whyMoves(why) : base.live,
      word: why ? <WhyChip why={why} /> : base.word,
      what: base.what,
      // Not again after a why that says for how long.
      time: why && whySaysTime(why) ? undefined : base.time,
      at: base.at,
      mark: why ? undefined : base.mark,
      say: base.say,
      notes: base.notes,
      answer: p.ask?.info ?? undefined,
      facts: facts.length > 0 ? <>{facts}</> : undefined,
    },
    details: p.details,
    acts,
    // Filled main buttons only where things wait on the owner.
    quietActs: p.group !== "needs",
    menu,
    flash: p.flash,
    face: row.bot_id != null ? p.face : p.homeFace,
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
          p.menuRef.current?.openAt(e.clientX, e.clientY)
        }
      : undefined,
    className: "scroll-mt-12",
    "data-pa-activity-row": row.key,
    ...base.data,
  } as ActivityCardProps
}

/** A watched pull request's number, as a fact. */
function PrFact({ row }: { row: ActivityRow }) {
  if (!row.pr) return null
  return (
    <FactLine icon={GitPullRequest} data-pa-row-pr={row.pr.number}>
      <Fact>#{row.pr.number}</Fact>
    </FactLine>
  )
}

/** The rows of its chain a row stands for (`folded`): a message its sender
 *  waits on an answer to while the receiver does this work for it — said
 *  among the work's facts ("糯米在等研发工程师回复 · 已等 3 小时"), what
 *  was written and the message's own buttons a section of its details:
 *  [Not needed] there takes the message back, not the work. */
function useFolded(
  row: ActivityRow,
  scope: RowScope
): { facts: ReactNode[]; sections: ReactNode[] } {
  const matterLine = useMatterLine()
  const matterTitle = useMatterTitle()
  const subs = (row.folded ?? []).filter(
    (r): r is ActivityRow & { item: ItemInfo } => r.item != null
  )
  if (subs.length === 0) return { facts: [], sections: [] }
  const facts = subs.map((sub) => (
    <FactLine
      key={sub.key}
      icon={MessagesSquare}
      data-pa-row-folded-line={sub.key}
    >
      <Fact className="shrink">
        {matterLine(sub, sub.item, scope.now).meta}
      </Fact>
    </FactLine>
  ))
  const sections = subs.map((sub) => (
    <DetailSection
      key={sub.key}
      label={matterLine(sub, sub.item, scope.now).meta}
      data-pa-row-folded={sub.key}
    >
      <p className="line-clamp-4 break-words whitespace-pre-line">
        {matterTitle(sub.item)}
      </p>
      {!scope.readOnly && hasItemActions(sub.item, null) ? (
        <div className="mt-2 flex flex-wrap items-center gap-1.5">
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
    </DetailSection>
  ))
  return { facts, sections }
}

/** "Today"'s row of it, the matter's buttons and due line on it — opening,
 *  as the matter did, the message it came from. A matter's row says who
 *  has it and how long, as its own row would. */
function TodayRowShell({ today, ...p }: ShellProps & { today: TodayRow }) {
  const tf = useTranslations("PersonalAgent.feed")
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
    waiting: p.group === "needs",
    now: p.scope.now,
    onOpen: opens?.run ?? null,
    readOnly: p.scope.readOnly,
    actions: p.acts,
    // Its work's rung says where it stands: the row's own word for it
    // would say it again, or otherwise.
    chipSaysState: ladder != null,
    // The chip it shows: its rung's, unless why it is where it is.
    chipRung: p.scope.mode === "v2" && p.row.why ? null : ladder,
    landsHere: landingTask(p.row, p.scope) != null,
  })
  const parts = props.parts
  const line = matter ? matterLine(p.row, matter, p.scope.now) : null
  // Its matter's words as its title: codeg's in the page's language.
  const title =
    item && today.title.trim() === item.summary.trim()
      ? matterTitle(item)
      : props.title
  // Where its work stands on the ladder, as its card said it (a pull
  // request stuck on a conflict, not just "finished") — its word; what the
  // row is, else.
  const rung = ladder ? (
    <LadderChip ladder={ladder} pr={p.dispatch?.task?.pr ?? null} />
  ) : null
  const word = rung ?? (line ? null : parts.what)
  const what =
    (line
      ? line.meta
      : [rung ? parts.what : null, parts.queued]
          .filter((w) => w != null)
          .join(" · ")) || undefined
  const callout = line?.callout ?? props.callout ?? null
  const base: CardBase = {
    title,
    // The owner's own: its project, a folder's badge alone — or, none,
    // "yours".
    ...(today.bot_id == null && today.project?.name
      ? { where: today.project.name }
      : { who: parts.who || undefined, where: parts.project }),
    // A board task no assistant has: what it is, in its place.
    kind:
      today.bot_id == null && today.task_id != null
        ? { icon: SquareKanban, label: tf("kindTask") }
        : null,
    tone: ladder
      ? ladderPillTone(ladder)
      : parts.failed
        ? "red"
        : GROUP_TONE[p.group],
    live: ladder ? MOVING_LADDERS.has(ladder) : p.group === "running",
    word,
    mark: ladder ? LADDER_MARK[ladder] : undefined,
    what,
    time: line ? undefined : props.time,
    // In full on its state's badge, even where its line says when.
    at: today.at,
    say: callout
      ? { text: callout.text, error: callout.tone === "error" }
      : null,
    notes: props.notes,
    facts:
      p.row.pr && !p.dispatch?.task ? <PrFact key="pr" row={p.row} /> : null,
    onOpen: opens?.run ?? null,
    openWhat: opens?.what,
    openLabel: props.openLabel,
    acts:
      props.actions != null || props.action != null ? (
        <>
          {props.actions}
          {props.action}
        </>
      ) : undefined,
    data: {
      "data-pa-today-row": today.kind,
      "data-key": today.key,
    },
  }
  return <ActivityCard {...finish(base, p)} />
}

/** A matter's line under its title (C1): who has it, whether it waits on
 *  the owner, and how long — "阿福在等研发回复 · 已等 3 分钟" — and, for a
 *  question whose answer's turn did not finish, the box that says so. */
function useMatterLine(): (
  row: ActivityRow,
  item: ItemInfo,
  now: number
) => {
  meta: string
  callout: { tone: "wait" | "error"; text: string } | null
} {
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

/** Handed-out work with no row of "today": who runs it, where it stands. */
function DispatchRowShell(p: ShellProps) {
  const openWork = useOpenWork()
  const nameOf = useRowBotName()
  const d = p.dispatch!
  const target = workTargetOf(d)
  const canOpen = canOpenWork(target)
  const error = d.state === "failed" ? d.error?.trim().split("\n")[0] : null
  const base: CardBase = {
    title: d.title,
    who: nameOf(p.row.bot_id) || undefined,
    where: d.folder_name,
    tone: ladderPillTone(d.ladder),
    live: MOVING_LADDERS.has(d.ladder),
    word: <LadderChip ladder={d.ladder ?? null} pr={d.task?.pr ?? null} />,
    mark: d.ladder ? LADDER_MARK[d.ladder] : undefined,
    time: formatRelative(d.updated_at, p.scope.now),
    at: d.updated_at,
    // Why it failed, its first line; the whole of it in its details.
    say: error ? { text: error, error: true, mono: true } : null,
    onOpen: canOpen ? () => openWork(target) : null,
    openWhat: "work",
    acts: p.acts,
  }
  return <ActivityCard {...finish(base, p)} />
}

/** A reminder, a follow-up, a question: its kind's icon, who has it and
 *  how long, and the way to the message it came from. */
function ItemRowShell({ item, ...p }: ShellProps & { item: ItemInfo }) {
  const td = useTranslations("PersonalAgent.detail.item")
  const matterLine = useMatterLine()
  const jumpTo = useJumpTo(p.scope.inDrawer)
  const matterTitle = useMatterTitle()
  const nameOf = useRowBotName()
  const origin = item.origin_timeline_id
  const bot = p.row.bot_id
  const line = matterLine(p.row, item, p.scope.now)
  const base: CardBase = {
    title: matterTitle(item),
    who: nameOf(bot) || undefined,
    tone: GROUP_TONE[p.group],
    live: p.group === "running",
    // Done by its assistant when it comes due: its word says so.
    word:
      item.at_due === "act" && item.due_at ? (
        <StatusPill tone="muted" data-pa-item-at-due="act">
          {td("act")}
        </StatusPill>
      ) : undefined,
    what: line.meta,
    say: line.callout
      ? { text: line.callout.text, error: line.callout.tone === "error" }
      : null,
    onOpen: origin != null && bot != null ? () => jumpTo(bot, origin) : null,
    openWhat: "message",
    acts: p.acts,
  }
  return <ActivityCard {...finish(base, p)} />
}

/** How a matter was settled today, as the words that say it go: what
 *  `closed.*` key, and whether that is the thing done. */
function closedKey(today: TodayRow, kind: ItemKind): string {
  const by = today.closed_by
  const how = today.closed_how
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
}

/** The ways a matter is settled that did it, not let it go: green. */
const CLOSED_DONE = new Set(["done", "agentDone", "answered", "replied"])

/** A matter settled today (C1, "done today"): what it was, who settled it
 *  and how — and, the owner's act on the panel, [Undo] while it can be. */
function MatterClosedShell({ today, ...p }: ShellProps & { today: TodayRow }) {
  const t = useTranslations("PersonalAgent.matter")
  const tt = useTranslations("PersonalAgent.today")
  const tf = useTranslations("PersonalAgent.feed.act")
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
  const how = today.closed_how
  const kind = (today.state ?? "reminder") as ItemKind
  const key = closedKey(today, kind)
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
        {/* What it takes back: the thing done, or just "Undo". */}
        {key === "done" ? tf("undoDone") : tt("undo")}
      </Button>
    ) : null
  const target = today.row_id
  const base: CardBase = {
    title,
    who: name || undefined,
    tone: CLOSED_DONE.has(key) ? "green" : "muted",
    what: t(`closed.${key}` as "closed.done", { name, peer, time }),
    onOpen: target != null && bot != null ? () => jumpTo(bot, target) : null,
    openWhat: "message",
    acts: action ?? undefined,
    data: { "data-pa-today-row": today.kind },
  }
  return <ActivityCard {...finish(base, p)} />
}
