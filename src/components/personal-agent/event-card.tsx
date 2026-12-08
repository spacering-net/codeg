"use client"

/**
 * News about work the assistant handed out, as a message from the assistant
 * that ran it. On top, the work's row — the one the reply that handed it out
 * carries (`WorkRow`), so the two read as the same work: that assistant's
 * avatar with its agent's mark, the work's title, who ran it as what and
 * where, how it stood when the news came, and the way to its session. Under
 * it, the note it ended with, and its result as the message's text: markdown
 * at the size of a reply's, cut at a few lines and faded, with the way to
 * read the rest under it. The latest news of a task carries its task card
 * (`TaskStrip`, 8.5) under the row. It quotes the reply that dispatched (or last
 * continued) the work, unless that is the message right above. Unread until
 * the assistant starts on it. The news of an acceptance check (7.5) says
 * which round it checked and what it found, with its evidence as the text.
 */

import { useEffect, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowUpRight,
  ChevronDown,
  ChevronUp,
  EyeOff,
  CornerDownRight,
  CornerUpLeft,
  MoreHorizontal,
  Repeat,
  ShieldCheck,
  TriangleAlert,
} from "lucide-react"

import { JsonRenderScope } from "@/components/ai-elements/json-render-pre"
import { MessageResponse } from "@/components/ai-elements/message"
import { MarkdownImageProvider } from "@/components/ai-elements/markdown-local-image"
import { usePersonalAgent } from "@/contexts/personal-agent-context"
import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import { useElapsedLabel } from "@/hooks/use-elapsed-label"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type { CheckVerdict, DispatchInfo, RoutineDraft } from "@/lib/types"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"
import { cn } from "@/lib/utils"

import {
  asHandoff,
  asVerdict,
  CheckLabel,
  handoffShows,
  HandoffSummary,
  LabeledRow,
  LabeledRows,
  VerdictChip,
} from "./acceptance-bits"
import {
  AcceptanceFacts,
  BoardNext,
  boardNextShown,
  Disclosure,
  FACT_LINK,
} from "./acceptance-fold"
import { CardLine } from "./card-line"
import type { MessageItem } from "./message-items"
import { MessageRow } from "./message-row"
import {
  asDispatchState,
  asMode,
  BUBBLE_MARKDOWN,
  canOpenWork,
  DispatchStateChip,
  MARKDOWN_LIST_ROOM,
  num,
  StateChip,
  CardMessage,
  SheetActions,
  SheetPart,
  str,
  UnreadMark,
  useOpenWork,
  useOtherAssistant,
  usePageScope,
  useWorkMeta,
  workTargetOf,
} from "./shared"
import {
  asLadder,
  hasTaskActions,
  LadderChip,
  TaskActions,
  TaskStrip,
  useStoppedWords,
  useWorkStoppable,
  WorkStopButton,
} from "./task-strip"
import { StateIcon, WorkRow } from "./work-card"
import { followupTitle } from "./dispatch-attachments"
import {
  useWorkIgnored,
  useWorkWaitRows,
  WorkIgnoreButton,
} from "./aux-parts/activity/row-dismiss"

type EventItem = Extract<MessageItem, { kind: "event" }>

/** The notes codeg writes itself (a restart, a lost connection, a deleted
 *  task), by what brought the news: worded in the owner's language. Any
 *  other note is an agent's own error, shown as it came. */
const OWN_NOTES = new Set(["boot", "lost", "gone"])

/** A result's text was written by work that ran in a folder of its own,
 *  not the assistant's working directory: only the images it names by an
 *  absolute path are found. */
export function ElsewhereImages({ children }: { children: ReactNode }) {
  return (
    <MarkdownImageProvider rootPath={null}>{children}</MarkdownImageProvider>
  )
}

/** The result, as the message's text, cut at six of its lines until asked
 *  for all. A proposal card shows its prompt the same way. */
export function CollapsedText({
  text,
  className,
}: {
  text: string
  className?: string
}) {
  const t = useTranslations("PersonalAgent.event")
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(text)
  const clipped = !expanded
  return (
    <div data-pa-result className={className}>
      <div
        ref={contentRef}
        id={contentId}
        className={cn(
          "break-words",
          MARKDOWN_LIST_ROOM,
          clipped && "max-h-[7.5rem] overflow-hidden",
          clipped && isOverflowing && "collapsed-content-fade"
        )}
      >
        <JsonRenderScope>
          <ElsewhereImages>
            {/* The result is cut at a length, not at a block: close what the
                cut left open (a fence, a list) as a stream would. */}
            <MessageResponse
              parseIncompleteMarkdown
              className={cn("text-sm", BUBBLE_MARKDOWN)}
            >
              {text}
            </MessageResponse>
          </ElsewhereImages>
        </JsonRenderScope>
      </div>
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          className="mt-1.5 inline-flex items-center gap-0.5 rounded-sm text-xs text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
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

/** The new work that took this failed work over (B1), from the card's
 *  `replaced_by`. */
function asReplacedBy(
  v: unknown
): { dispatchId: number; title: string; rowId: number | null } | null {
  if (!v || typeof v !== "object") return null
  const r = v as Record<string, unknown>
  if (typeof r.dispatch_id !== "number" || typeof r.title !== "string")
    return null
  return {
    dispatchId: r.dispatch_id,
    title: r.title,
    rowId: typeof r.row_id === "number" ? r.row_id : null,
  }
}

/** How codeg went on from a restart's interruption (7.3), from the card's
 *  `auto_retry`: retried, retrying, asked, out of retries. */
export function useRetryLine(): (v: unknown) => string | null {
  const t = useTranslations("PersonalAgent.event.retry")
  return (v) => {
    if (!v || typeof v !== "object") return null
    const r = v as Record<string, unknown>
    const attempt = typeof r.attempt === "number" ? r.attempt : 0
    const max = typeof r.max === "number" ? r.max : 0
    switch (r.state) {
      case "pending":
        return t("pending", { attempt, max })
      case "retried":
        return t("retried", { attempt, max })
      case "failed":
        return t("failed", {
          error: typeof r.error === "string" ? r.error : "",
        })
      case "asked":
        return t("asked")
      case "exhausted":
        return t("exhausted", { max })
      default:
        return null
    }
  }
}

/** "Answered for you N times": the questions and plan approvals of the
 *  work its assistant answered for the owner (7.3.1). */
export function AnsweredForYou({
  count,
  className,
}: {
  count: number
  className?: string
}) {
  const t = useTranslations("PersonalAgent.ask")
  if (count <= 0) return null
  return (
    <p
      data-pa-answered-for-you={count}
      className={cn("text-xs text-muted-foreground", className)}
    >
      {t("answeredForYou", { count })}
    </p>
  )
}

/** "Every week, like this": a routine handing out the same work, at this
 *  weekday and time (6.9). */
function weeklyDraft(info: DispatchInfo): RoutineDraft {
  const now = new Date()
  return {
    title: info.title,
    what: info.prompt,
    kind: "dispatch",
    cron: `${now.getMinutes()} ${now.getHours()} * * ${now.getDay()}`,
    dispatch: {
      mode: info.mode,
      project_id: info.mode === "chat" ? null : info.folder_id,
      deliverable:
        info.mode === "task"
          ? info.deliverable === "report"
            ? "report"
            : "change"
          : null,
    },
  }
}

/** The work's buttons, its card's last band: the board's next step for
 *  accepted work first ([Merge…]), then the task card's, then [Stop] at
 *  the end while the work is under way — none of it when there is no button
 *  to show. */
function EventActions({
  strip,
  live,
  next,
  review = false,
  work = null,
  open = null,
  tools = null,
}: {
  strip: DispatchInfo | null
  /** The work as it is now, on its latest news: [Stop] while it moves. */
  live: DispatchInfo | null
  /** The work accepted, as it is now: the board's next step. Its task's
   *  details, once opened from it, stay open while it is passed. */
  next?: DispatchInfo | null
  /** Offer [Review] as the board's step for a task in review with no
   *  acceptance (the work's own card, not while a check is on it). */
  review?: boolean
  /** The work as it is now, on the card that says where it stands: [Ignore]
   *  while it waits on the owner — the same as its rows' on the activity —
   *  and, ignored as it stands, its buttons folded away. */
  work?: DispatchInfo | null
  /** Opens the work's session — the card's head no longer does: [View the
   *  work session] among its buttons, unless the task card's are there
   *  with the same one. */
  open?: (() => void) | null
  /** What else the card's head offered (the way to its source, making it
   *  a routine, folding it): buttons of their own after the rest. */
  tools?: ReactNode
}) {
  const t = useTranslations("PersonalAgent.event")
  const tTask = useTranslations("PersonalAgent.taskCard")
  const { readOnly } = usePageScope()
  const { botId } = usePersonalAgent()
  const stoppable = useWorkStoppable(live)
  const waiting = useWorkWaitRows(botId, readOnly ? null : (work?.id ?? null))
  // Ignored as it stands: its buttons folded away under a line that says
  // so, a click from showing again.
  const ignored = useWorkIgnored(botId, work?.id ?? null) && !waiting
  const [unfolded, setUnfolded] = useState(false)
  // Ignored afresh (it waited again, and was ignored again): folded again.
  if (!ignored && unfolded) setUnfolded(false)
  const showsNext = next != null && boardNextShown(next, readOnly, review)
  const taskOpens = strip?.task != null && canOpenWork(workTargetOf(strip))
  const openButton =
    open && !taskOpens ? (
      <Button size="sm" variant="secondary" data-pa-work-open onClick={open}>
        <ArrowUpRight aria-hidden className="rtl:-scale-x-100" />
        {tTask("openSession")}
      </Button>
    ) : null
  const ownTools = openButton != null || tools != null
  const buttons =
    (strip != null && hasTaskActions(strip)) ||
    stoppable ||
    showsNext ||
    ownTools
  if (!buttons && !waiting && !ignored) {
    // Nothing to show: the board's step still holds the task's details it
    // opened while the work moves on.
    return next ? <BoardNext now={next} review={review} /> : null
  }
  const folded = ignored && !(buttons && unfolded)
  const ignoredLine = (
    <>
      <EyeOff aria-hidden className="size-3.5" />
      {t("ignored")}
    </>
  )
  return (
    <SheetActions
      data-pa-event-actions
      data-pa-ignored={folded ? "" : undefined}
      className={folded ? "py-2" : undefined}
    >
      {/* The board's step first, in the same place folded or not: folded,
          held, not shown — the task's details it opened stay open. */}
      {next ? (
        <div className={folded ? "hidden" : "contents"}>
          <BoardNext now={next} review={review} />
        </div>
      ) : null}
      {folded ? (
        buttons ? (
          <button
            type="button"
            aria-expanded={false}
            onClick={() => setUnfolded(true)}
            data-pa-actions-unfold
            className="flex min-h-7 min-w-0 flex-1 items-center gap-1.5 rounded-md text-xs text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          >
            {ignoredLine}
            <span className="ms-auto inline-flex items-center gap-0.5">
              {t("showActions")}
              <ChevronDown aria-hidden className="size-3.5" />
            </span>
          </button>
        ) : (
          <p className="flex min-h-7 items-center gap-1.5 text-xs text-muted-foreground">
            {ignoredLine}
          </p>
        )
      ) : (
        <>
          {strip ? <TaskActions d={strip} /> : null}
          {openButton}
          {tools}
          {/* At the end: [Stop] while it moves, [Ignore] while it waits on
              the owner — or, ignored and opened, the way to fold it again. */}
          {(live && stoppable) || waiting || ignored ? (
            <span className="ms-auto flex items-center gap-2">
              {live && stoppable ? <WorkStopButton d={live} /> : null}
              <WorkIgnoreButton bot={botId} waiting={waiting} />
              {ignored ? (
                <button
                  type="button"
                  aria-expanded
                  onClick={() => setUnfolded(false)}
                  data-pa-actions-fold
                  className="inline-flex h-8 items-center gap-1.5 rounded-md text-xs text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  {ignoredLine}
                  <ChevronUp aria-hidden className="size-3.5" />
                </button>
              ) : null}
            </span>
          ) : null}
        </>
      )}
    </SheetActions>
  )
}

/** The work head's ⋯ (D1): done, and not a routine's already — make it
 *  one, every week at this weekday and time to start with (6.9). */
function WorkMenu({
  info,
  botId,
}: {
  info: DispatchInfo
  botId: number | null
}) {
  const t = useTranslations("PersonalAgent")
  const openRoutineEditor = usePersonalAgentUi((s) => s.openRoutineEditor)
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          size="icon-xs"
          variant="ghost"
          className="text-muted-foreground hover:text-foreground"
          aria-label={t("routines.more")}
          title={t("routines.more")}
          data-pa-work-menu
        >
          <MoreHorizontal aria-hidden className="size-4" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-36">
        <DropdownMenuItem
          onSelect={() =>
            openRoutineEditor({
              botId,
              routineId: null,
              draft: weeklyDraft(info),
              noticeId: null,
            })
          }
          data-pa-weekly
        >
          <Repeat aria-hidden />
          {t("event.makeRoutine")}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The work card's [Make it a routine…] (D1), at its foot: done, and not a
 *  routine's already — every week at this weekday and time to start with
 *  (6.9). */
function MakeRoutineButton({
  info,
  botId,
}: {
  info: DispatchInfo
  botId: number | null
}) {
  const t = useTranslations("PersonalAgent")
  const openRoutineEditor = usePersonalAgentUi((s) => s.openRoutineEditor)
  return (
    <Button
      size="sm"
      variant="secondary"
      data-pa-weekly
      onClick={() =>
        openRoutineEditor({
          botId,
          routineId: null,
          draft: weeklyDraft(info),
          noticeId: null,
        })
      }
    >
      <Repeat aria-hidden />
      {t("event.makeRoutine")}
    </Button>
  )
}

/** The whole of a result's text, as the message's markdown. */
function WholeText({ text }: { text: string }) {
  return (
    <div data-pa-result className={cn("break-words", MARKDOWN_LIST_ROOM)}>
      <JsonRenderScope>
        <ElsewhereImages>
          <MessageResponse
            parseIncompleteMarkdown
            className={cn("text-sm", BUBBLE_MARKDOWN)}
          >
            {text}
          </MessageResponse>
        </ElsewhereImages>
      </JsonRenderScope>
    </div>
  )
}

/** What a result's text shows (`ResultText`) and whether the way to the
 *  rest does (`toggles`), read the same by the text and by a line of facts
 *  that carries that way instead (`ResultToggle`). */
type ResultFoldIn = {
  rowId: number
  gist: string | null
  /** The note it ended with (a failure's reason). */
  note: string | null
  text: string | null
  covered: boolean
  whole?: boolean
}

function useResultFold(fold: ResultFoldIn) {
  const asked = usePersonalAgentUi((s) => s.openResults[fold.rowId] === true)
  return resultFoldOf(fold, asked)
}

/** {@link useResultFold}, with whether the owner opened it (`asked`) read
 *  already. */
function resultFoldOf(
  { gist, text, covered, note, whole = false }: ResultFoldIn,
  asked: boolean
) {
  const leads = whole && !covered
  const open = asked || leads
  const folded = covered && !open
  // Nothing more to open: the gist is the whole of it.
  const more = text != null && text.trim() !== "" && text.trim() !== gist
  const toggles = !leads && (more || (covered && !!(gist || note)))
  return { asked, leads, open, folded, more, toggles }
}

/** The way to a result's whole text: a chevron to the side, down once
 *  open — on a check's line when its news has one (its evidence), else
 *  under the text. */
function ResultToggle(props: ResultFoldIn) {
  const t = useTranslations("PersonalAgent.event")
  const setOpen = usePersonalAgentUi((s) => s.setResultOpen)
  const { open, toggles } = useResultFold(props)
  if (!toggles) return null
  return (
    <button
      type="button"
      onClick={() => setOpen(props.rowId, !open)}
      aria-expanded={open}
      data-pa-show-text
      className={cn(FACT_LINK, "self-start text-xs")}
    >
      {props.whole ? t("acceptanceEvidence") : t("report")}
      <Disclosure open={open} />
    </button>
  )
}

/** What the work reported, a row of the card's `LabeledRows` under what it
 *  was handed: the note it ended with, then its text — cut at a few lines,
 *  faded, with the way to the rest under it once it is cut, as the handoff's
 *  words above it are. */
function ReportRow({ note, text }: { note: string | null; text: string }) {
  const t = useTranslations("PersonalAgent.event")
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(text)
  const clipped = !expanded
  return (
    <LabeledRow label={t("report")} data-pa-result-text>
      {note ? (
        <p className="leading-5 break-words text-muted-foreground">{note}</p>
      ) : null}
      {text ? (
        <div
          ref={contentRef}
          id={contentId}
          data-pa-report
          className={cn(
            "w-full min-w-0 break-words",
            MARKDOWN_LIST_ROOM,
            clipped && "max-h-[6.25rem] overflow-hidden",
            clipped && isOverflowing && "collapsed-content-fade"
          )}
        >
          <JsonRenderScope>
            <ElsewhereImages>
              {/* Cut at a height, not at a block: close what the cut left
                  open (a fence, a list) as a stream would. */}
              <MessageResponse
                parseIncompleteMarkdown
                className={cn(
                  "text-xs leading-5 text-foreground/85",
                  BUBBLE_MARKDOWN
                )}
              >
                {text}
              </MessageResponse>
            </ElsewhereImages>
          </JsonRenderScope>
        </div>
      ) : null}
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          data-pa-show-text
          className="inline-flex items-center gap-0.5 rounded-sm leading-5 text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          {expanded ? t("less") : t("more")}
          {expanded ? (
            <ChevronUp className="size-3.5" aria-hidden />
          ) : (
            <ChevronDown className="size-3.5" aria-hidden />
          )}
        </button>
      ) : null}
    </LabeledRow>
  )
}

/** The result's text, folded to its gist until asked for (A1): the gist in a
 *  line or two and the way to the whole — and, once a reply said what came
 *  of it (`covered`), the way to the whole alone, the gist and the note it
 *  ended with folded in with the text. Opened, it stays open while the
 *  list holds the card, kept by row in the store. A text that is itself
 *  the point (`whole`: a check's evidence) shows until a reply said it.
 *  `toggle` `false`: the way to the whole is on the card's line of facts. */
function ResultText({
  unfolded = false,
  toggle = true,
  ...fold
}: ResultFoldIn & {
  /** A card folded to a line, opened (D8): its whole text shows, and the
   *  way back is the card's own. */
  unfolded?: boolean
  toggle?: boolean
}) {
  const { gist, note, text } = fold
  const { asked, leads, open, folded, more, toggles } = useResultFold(fold)
  if (unfolded) {
    if (!note && !(text ?? gist)) return null
    return (
      <div className="flex min-w-0 flex-col gap-1.5" data-pa-result-text>
        {note ? (
          <p className="text-xs break-words text-muted-foreground">{note}</p>
        ) : null}
        {text ? (
          <WholeText text={text} />
        ) : gist ? (
          <p className="text-sm leading-5 break-words text-foreground">
            {gist}
          </p>
        ) : null}
      </div>
    )
  }
  const ownToggle = toggle && toggles
  // Nothing to draw: no part of it, so the card's band can close.
  if (
    !(note && !folded) &&
    !(gist && !folded && !open) &&
    !(leads && text) &&
    !(asked && text) &&
    !ownToggle
  )
    return null
  return (
    <div className="flex min-w-0 flex-col gap-1.5" data-pa-result-text>
      {note && !folded ? (
        <p className="text-xs break-words text-muted-foreground">{note}</p>
      ) : null}
      {gist && !folded && !open ? (
        <p
          className={cn(
            "text-sm leading-5 break-words text-foreground",
            // Cut only when the whole is a click away.
            more && "line-clamp-2"
          )}
          data-pa-gist
        >
          {gist}
        </p>
      ) : null}
      {/* A text that leads shows as a result always did, cut at a few lines;
          one the owner opened shows whole — the click was for all of it. */}
      {leads && text ? <CollapsedText text={text} /> : null}
      {asked && text ? <WholeText text={text} /> : null}
      {ownToggle ? <ResultToggle {...fold} /> : null}
    </div>
  )
}

export function EventCard({ item }: { item: EventItem }) {
  return item.line ? <EventLine item={item} /> : <EventCardView item={item} />
}

/** News drawn as a line in the middle (`CardLine`): a check's — which
 *  round, of what, what it found — or news of work whose own card is above
 *  — its report, and how it stood then, or what its acceptance found. The
 *  card a click away. */
function EventLine({ item }: { item: EventItem }) {
  const t = useTranslations("PersonalAgent")
  const { dispatchById } = usePersonalAgent()
  const row = item.row
  const data = row.data
  const info =
    row.dispatch_id != null ? dispatchById.get(row.dispatch_id) : undefined
  const title = info?.title ?? str(data, "title") ?? row.body
  const checkFor = num(data, "check_for")
  const round = num(data, "check_round")
  const state = asDispatchState(data?.state)
  // What a check found: its own, or — on a work's news — its acceptance's,
  // as its card's acceptance says it (`AcceptanceFacts`): not a card of an
  // earlier round than the check under way.
  const fold = item.acceptance
  const cardCheck = fold?.card ? num(fold.card.data, "check_dispatch_id") : null
  const found = fold
    ? (fold.result ??
      (fold.card != null &&
      (fold.check == null || fold.check.dispatch_id === cardCheck)
        ? fold.card
        : null))
    : null
  // A work's acceptance says how its run came out only while the news is
  // of a run that came to be checked (in review, done): a run that failed
  // or stopped since says so, not an earlier run's verdict.
  // Nor a board task's run since that no check of it has looked at (sent
  // back, run again): its acceptance is of an earlier run.
  const earlierRun =
    info?.task != null &&
    info.acceptance != null &&
    info.acceptance.current === false
  const checkable =
    !earlierRun &&
    (state == null || state === "review" || state === "completed")
  // A check under way, nothing found yet: which round.
  const checking =
    checkFor == null && fold?.check != null && found == null && checkable
      ? (num(fold.check.data, "check_round") ?? 1)
      : null
  const verdict =
    checkFor != null
      ? data?.verdict != null
        ? asVerdict(data.verdict)
        : null
      : found
        ? asVerdict(found.data?.verdict)
        : null
  const hasVerdict =
    checkFor != null ? data?.verdict != null : found != null && checkable
  const label =
    checkFor != null
      ? round != null && round > 1
        ? t("event.line.checkRound", { round, title })
        : t("event.line.check", { title })
      : t("event.line.report", { title })
  const trailing = hasVerdict ? (
    <span className={cn("font-medium", verdictText(verdict))}>
      {checkFor != null
        ? t(
            `acceptance.verdict.${verdict ?? "unverified"}` as "acceptance.verdict.pass"
          )
        : t("event.line.accepted", {
            verdict: t(
              `acceptance.verdict.${verdict ?? "unverified"}` as "acceptance.verdict.pass"
            ),
          })}
    </span>
  ) : checking != null ? (
    t("feed.checking", { round: checking })
  ) : state ? (
    t(`state.${state}` as "state.completed")
  ) : null
  return (
    <CardLine
      rowId={row.id}
      data-pa-event-line-card={checkFor != null ? "check" : "news"}
      icon={
        checkFor != null ? (
          <ShieldCheck
            aria-hidden
            className={cn("size-3.5 shrink-0", verdictText(verdict))}
          />
        ) : (
          <StateIcon state={state} />
        )
      }
      label={label}
      trailing={trailing}
      unread={row.read_at == null}
      card={<EventCardView item={item} bare />}
    />
  )
}

/** A verdict's words' colour on a line: passed green, failed red,
 *  unverified amber. */
function verdictText(v: CheckVerdict | null): string {
  switch (v) {
    case "pass":
      return "text-emerald-700 dark:text-emerald-300"
    case "fail":
      return "text-red-700 dark:text-red-300"
    default:
      return "text-amber-700 dark:text-amber-300"
  }
}

/** The news as its card: a message of its own — or, `bare`, the card
 *  alone, in the bubble its line opens (whole, never folded to a line). */
function EventCardView({
  item,
  bare = false,
}: {
  item: EventItem
  bare?: boolean
}) {
  const t = useTranslations("PersonalAgent")
  const { dispatchById, botId } = usePersonalAgent()
  const { readOnly, jumpTo, agentName } = usePageScope()
  const otherAssistant = useOtherAssistant()
  const openWork = useOpenWork()
  const meta = useWorkMeta()
  const row = item.row
  const data = row.data
  const info =
    row.dispatch_id != null ? dispatchById.get(row.dispatch_id) : undefined
  // How the work stood when the news came: the news from before a
  // follow-up still says the work went to review.
  const newsState = asDispatchState(data?.state)
  // Where it stood on the PR ladder then (8.5); older news says its state.
  const newsLadder = asLadder(data?.ladder)
  // The latest news says where the work stands now: the check that was
  // running when it came has passed, the work been accepted, merged — one
  // card, moving on, not a head that says one thing and the strip under it
  // another. Not when a card of the work drawn after it (a follow-up under
  // way) says so, nor before the page read the work past this news: a read
  // no newer than the news that has the work in another state is from
  // before it (a read since — a retry — says where it is now).
  const stale =
    info != null &&
    info.state !== newsState &&
    !(Date.parse(info.updated_at) > Date.parse(row.created_at))
  const now =
    item.latest && !item.behind && info != null && !stale ? info : null
  const state = now ? now.state : newsState
  const mode = info?.mode ?? asMode(data?.mode)
  const excerpt = str(data, "excerpt")
  const cause = str(data, "cause")
  const rawNote = str(data, "note")
  const stoppedWords = useStoppedWords()
  const note =
    cause === "stopped"
      ? stoppedWords(str(data, "stopped_by"), str(data, "reason"), agentName)
      : rawNote && cause && OWN_NOTES.has(cause)
        ? t(`event.note.${cause}` as "event.note.boot")
        : rawNote
  const title = info?.title ?? str(data, "title") ?? row.body
  const retry = useRetryLine()(data?.auto_retry)
  // Taken over by new work (B1): who, and a way to it.
  const replacedBy = asReplacedBy(data?.replaced_by)
  const target = workTargetOf(info, row)
  const unread = row.read_at == null
  // The acceptance check of other work (7.5): its verdict, and its evidence
  // as the text.
  const checkFor = num(data, "check_for")
  const checkRound = num(data, "check_round")
  const verdict = asVerdict(data?.verdict)
  const evidence = str(data, "evidence")
  const shown = checkFor != null && evidence ? evidence : excerpt
  // What came of it in a sentence (A1), as the server read it; a check's
  // verdict says it, its evidence is the text.
  const gist = checkFor == null ? str(data, "gist") : null
  // Another assistant's work (handed over) is named so; its own is not.
  const by = otherAssistant(info)
  // The commit it landed as, on the news of the merge (A5).
  const mergeCommit = newsLadder === "merged" ? str(data, "merge_commit") : null
  const mergedAs = mergeCommit ? mergeCommit.slice(0, 7) : null
  // The task card, on the latest news of its work: where it stands now.
  // Work under way again (a follow-up) has a card of its own that carries
  // it, and its [Stop].
  // Not in a line's bubble: the work's own card above shows where it
  // stands; the bubble is this news's — what it reported, what a check
  // found.
  const strip = now?.task && !bare ? now : null
  const answered = item.latest && info ? info.answered_for_you : 0
  const weekly =
    item.latest &&
    info &&
    info.state === "completed" &&
    checkFor == null &&
    info.routine_id == null &&
    !readOnly
      ? info
      : null
  // Its acceptance, folded into it as its head (A4).
  const acceptance = item.acceptance
  // The pills of its work that made way for it (P6.3 5): what done looks
  // like, as the work's own pill said it (not a follow-up's).
  const origin = item.pills.find((p) => p.data?.followup !== true) ?? null
  const handed = origin
    ? (info?.handoff ?? asHandoff(origin.data?.handoff))
    : null
  // Only one with something to show: no empty row to hold the band open.
  // Nor, in the bubble, what the work was handed: its own card's.
  const handoff = handed && handoffShows(handed) && !bare ? handed : null
  // A result made on what the work had then, when the owner has added to
  // it since.
  const resultVersion = num(data, "result_version")
  const staleResult =
    resultVersion != null &&
    info?.handoff != null &&
    info.handoff.version > resultVersion
  // Folded to a line (D8): news a reply reported, of work in a chat or a
  // session — not a board task's, a check's, a work's head with its
  // acceptance, nor an automatic retry that failed since (why is said on
  // it alone); and every stop. Opened, the whole card; closed, the line.
  const autoRetry = data?.auto_retry
  const retryFailed =
    autoRetry != null &&
    typeof autoRetry === "object" &&
    (autoRetry as { state?: unknown }).state === "failed"
  const stopped = cause === "stopped"
  // Work going on again since (a question answered): open, its [Stop] on
  // it.
  const moving = useWorkStoppable(now)
  const foldable =
    !moving &&
    checkFor == null &&
    acceptance == null &&
    (stopped || (item.covered && mode !== "task" && !retryFailed))
  const unfolded = usePersonalAgentUi((s) => s.openResults[row.id] === true)
  const setUnfolded = usePersonalAgentUi((s) => s.setResultOpen)
  const folded = foldable && !unfolded && !bare
  const actions = {
    rowId: row.id,
    text:
      [str(data, "title"), excerpt].filter(Boolean).join("\n\n") || row.body,
    at: row.created_at,
  }
  if (folded) {
    return (
      <MessageRow
        rowId={row.id}
        side="start"
        gap={item.gap}
        tail={item.tail}
        roomy
        actions={actions}
        aside={unread ? <UnreadMark /> : null}
      >
        <CardMessage data-pa-event-card data-pa-event-line>
          <div className="flex min-w-0 items-center gap-1 px-3 py-1.5">
            <button
              type="button"
              aria-expanded={false}
              data-pa-event-unfold
              onClick={() => setUnfolded(row.id, true)}
              className="flex min-h-7 min-w-0 flex-1 items-center gap-2 rounded-md text-start focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            >
              <StateIcon state={state} />
              <span className="min-w-0 truncate font-medium text-foreground">
                {title}
              </span>
              <span className="min-w-0 shrink-[2] truncate text-xs text-muted-foreground">
                {stopped && note
                  ? note
                  : state
                    ? t(`state.${state}` as "state.completed")
                    : null}
              </span>
              <ChevronDown
                className="size-3.5 shrink-0 text-muted-foreground"
                aria-hidden
              />
            </button>
            {weekly ? <WorkMenu info={weekly} botId={botId} /> : null}
          </div>
        </CardMessage>
      </MessageRow>
    )
  }
  // What came of it, and the way to its whole text: on the line of what a
  // check found when there is one, else under the text.
  const resultFold: ResultFoldIn = {
    rowId: row.id,
    gist,
    note,
    text: shown,
    // The news of a merge is the work's head alone (A5): what came of the
    // work its earlier card said, and the owner merged it.
    covered: item.covered || newsLadder === "merged",
    whole: checkFor != null,
  }
  // What the work reported is a row under what it was handed; a check's
  // evidence leads as its text, the way to it — once a reply said it — on
  // the check's line.
  // What it reported, whole — cut at a few lines on the card — or, with
  // no text kept, its gist.
  const reportText = shown?.trim() || gist?.trim() || ""
  const reported = checkFor == null && !foldable && (!!note || !!reportText)
  const toggleOnLine = checkFor != null
  const resultToggle = toggleOnLine ? <ResultToggle {...resultFold} /> : null
  const facts =
    !!handoff ||
    reported ||
    staleResult ||
    strip != null ||
    answered > 0 ||
    retry != null ||
    replacedBy != null ||
    checkFor != null ||
    acceptance != null
  // The work and its news one card, no bubble round it: the work its head
  // — the way to the reply it answers at the end of its line, when that is
  // not the message above (A2) — then where it stands, what came of it and
  // its buttons, a hairline between.
  // Its head the work, nothing on it to press: the way to its session,
  // to the reply it answers (when that is not the message above, A2), to
  // make it a routine and to fold it again are buttons at its foot.
  const sourceRow =
    row.reply_to != null && !item.quotesPrevious ? row.reply_to : null
  const tools =
    sourceRow != null || weekly || (foldable && !bare) ? (
      <>
        {sourceRow != null ? (
          <Button
            size="sm"
            variant="secondary"
            data-pa-work-source
            onClick={() => jumpTo(sourceRow)}
          >
            <CornerUpLeft aria-hidden className="rtl:-scale-x-100" />
            {t("event.source")}
          </Button>
        ) : null}
        {weekly ? <MakeRoutineButton info={weekly} botId={botId} /> : null}
        {foldable && !bare ? (
          <Button
            size="sm"
            variant="secondary"
            aria-expanded
            data-pa-event-fold
            onClick={() => setUnfolded(row.id, false)}
          >
            <ChevronUp aria-hidden />
            {t("event.fold")}
          </Button>
        ) : null}
      </>
    ) : null
  const card = (
    <CardMessage tone="sky" data-pa-event-card>
      <WorkRow
        head
        mode={mode}
        title={title}
        // The commit a merge landed as ends the line under the title (A5).
        meta={[
          meta({
            by,
            mode,
            folder: info?.folder_name ?? null,
          }),
          mergedAs,
        ]
          .filter(Boolean)
          .join(" · ")}
        chip={
          now ? (
            newsLadder || now.task ? (
              <LadderChip ladder={now.ladder} pr={now.task?.pr} />
            ) : (
              <DispatchStateChip state={now.state} />
            )
          ) : newsLadder ? (
            <LadderChip ladder={newsLadder} />
          ) : (
            <DispatchStateChip state={state} />
          )
        }
        onOpen={null}
      />
      {/* One band under the head: what it was handed, where it stands,
            what it said in passing, what a check found, what came of it. */}
      {/* Closed when nothing in it draws. */}
      <SheetPart className="flex flex-col gap-2.5 empty:hidden [&:not(:has(>:not(:empty)))]:hidden">
        {facts ? (
          <div
            className="flex min-w-0 flex-col gap-2.5 empty:hidden"
            data-pa-event-facts
          >
            {handoff || reported ? (
              <LabeledRows>
                {handoff ? <HandoffSummary handoff={handoff} inRows /> : null}
                {reported ? <ReportRow note={note} text={reportText} /> : null}
              </LabeledRows>
            ) : null}
            {staleResult ? (
              <p
                className="text-xs break-words text-amber-700 dark:text-amber-300"
                data-pa-stale-result
              >
                {t("dispatchCard.staleResult")}
              </p>
            ) : null}
            {strip ? (
              // The head says where it stands, and its line the project.
              <TaskStrip d={strip} folder={false} />
            ) : null}
            {answered > 0 ? <AnsweredForYou count={answered} /> : null}
            {retry ? (
              <p
                className="text-xs break-words text-muted-foreground"
                data-pa-retry
              >
                {retry}
              </p>
            ) : null}
            {replacedBy ? (
              <p
                className="text-xs break-words text-muted-foreground"
                data-pa-replaced-by={replacedBy.dispatchId}
              >
                {replacedBy.rowId != null ? (
                  <button
                    type="button"
                    className="underline-offset-2 hover:text-foreground hover:underline focus-visible:underline"
                    onClick={() => jumpTo(replacedBy.rowId!)}
                  >
                    {t("event.replacedBy", { title: replacedBy.title })}
                  </button>
                ) : (
                  t("event.replacedBy", { title: replacedBy.title })
                )}
              </p>
            ) : null}
            {checkFor != null ? (
              <div
                className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs"
                data-pa-check-result={verdict ?? ""}
              >
                <div className="flex items-center gap-1.5">
                  <CheckLabel round={checkRound} />
                  {data?.verdict !== undefined && data?.verdict !== null ? (
                    <VerdictChip verdict={verdict} />
                  ) : null}
                </div>
                {resultToggle}
              </div>
            ) : null}
            {acceptance ? <AcceptanceFacts fold={acceptance} /> : null}
          </div>
        ) : null}
        {/* What came of it: its gist, the note it ended with, the way to
              the whole text. */}
        {reported ? null : (
          <ResultText
            {...resultFold}
            unfolded={foldable}
            toggle={!toggleOnLine}
          />
        )}
      </SheetPart>
      {/* The board's next step for accepted work, the task card's
            buttons, and [Stop] while the work is under way — on its latest
            news only. */}
      <EventActions
        strip={strip}
        live={now}
        // Not in a line's bubble: the work's own card above offers it,
        // and the task's dialogs it opens outlive the bubble there. No
        // [Review] here (an earlier round's acceptance with a new round
        // under way): the work's own card offers that.
        next={!bare && acceptance?.card != null ? now : null}
        // [Ignore] is the work's own card's, not a line's bubble's.
        work={item.latest && !item.behind && !bare ? (info ?? null) : null}
        open={canOpenWork(target) ? () => openWork(target) : null}
        tools={tools}
      />
    </CardMessage>
  )
  if (bare) return card
  return (
    <MessageRow
      rowId={row.id}
      side="start"
      gap={item.gap}
      tail={item.tail}
      roomy
      actions={actions}
      aside={unread ? <UnreadMark /> : null}
    >
      {card}
    </MessageRow>
  )
}

type WorkItem = Extract<MessageItem, { kind: "work" }>

/** The clock, every 15 seconds while `on`: a running work's elapsed time. */
function useTicking(on: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!on) return
    const timer = setInterval(() => setNow(Date.now()), 15_000)
    return () => clearInterval(timer)
  }, [on])
  return now
}

/**
 * Work handed out that has no news yet, as the card its news will be (the
 * news takes its place): the same head — the work, how and where it runs,
 * where it stands and for how long while it runs, the way to its session —
 * what it was handed, its task card, and [Stop] while it is under way.
 * A follow-up's says it continues the work.
 */
export function WorkCard({ item }: { item: WorkItem }) {
  return item.line ? <WorkLine item={item} /> : <WorkCardView item={item} />
}

/** A follow-up's card drawn as a line in the middle (`CardLine`): how it
 *  reached the work — guided into its turn, as its next turn, a note, or
 *  continued — and that it never went out, if it did not. The work's own
 *  card says where it stands; this one a click away. */
function WorkLine({ item }: { item: WorkItem }) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  const { dispatchById } = usePersonalAgent()
  const row = item.row
  const info =
    row.dispatch_id != null ? dispatchById.get(row.dispatch_id) : undefined
  const notSent = row.data?.failed === true
  const title = followupTitle(t, row.data, info?.title ?? row.body)
  return (
    <CardLine
      rowId={row.id}
      data-pa-work-line
      icon={
        notSent ? (
          <TriangleAlert
            aria-hidden
            className="size-3.5 shrink-0 text-red-600 dark:text-red-400"
          />
        ) : (
          <CornerDownRight
            aria-hidden
            className="size-3.5 shrink-0 rtl:-scale-x-100"
          />
        )
      }
      label={title}
      trailing={
        notSent ? (
          <span className="text-red-600 dark:text-red-400">{t("notSent")}</span>
        ) : null
      }
      card={<WorkCardView item={item} bare />}
    />
  )
}

function WorkCardView({
  item,
  bare = false,
}: {
  item: WorkItem
  /** The card alone, in the bubble its line opens. */
  bare?: boolean
}) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  const { dispatchById } = usePersonalAgent()
  const { agentName } = usePageScope()
  const otherAssistant = useOtherAssistant()
  const openWork = useOpenWork()
  const meta = useWorkMeta()
  const stoppedWords = useStoppedWords()
  const elapsedLabel = useElapsedLabel()
  const row = item.row
  const data = row.data
  const info =
    row.dispatch_id != null ? dispatchById.get(row.dispatch_id) : undefined
  const state = info?.state ?? asDispatchState(data?.state)
  const mode = info?.mode ?? asMode(data?.mode)
  const followup = data?.followup === true
  const name = info?.title ?? row.body
  const title = followupTitle(t, data, name)
  // What the card is about: a follow-up's own — what it added to the
  // work's handoff (the owner's words, the notes), or the words it sent,
  // or why it did not go out — not what the work was handed first, which
  // the work's own card shows.
  const own = followup ? asHandoff(data?.handoff) : null
  const excerpt = followup ? str(data, "excerpt")?.trim() || null : null
  // The envelope a handoff's additions go out in: not words to show.
  const envelope = excerpt?.startsWith("<codeg-") ?? false
  // A row sent before its card kept what it added has none of it to show
  // (only the envelope's start): its head says what it was.
  const handoff = followup
    ? own && handoffShows(own)
      ? own
      : null
    : (info?.handoff ?? asHandoff(data?.handoff))
  // Its words, when it sent words of its own — or what codeg had the work
  // do (a pull request round's contract).
  const sent = followup
    ? own?.task_excerpt?.trim() || (!own && !envelope ? excerpt : null)
    : null
  const sendError =
    followup && data?.failed === true ? str(data, "error") : null
  const by = otherAssistant(info)
  const target = workTargetOf(info, row)
  // A follow-up that never went out (a turn laid out by step keeps its
  // card): that, rather than where the work stands.
  const notSent = data?.failed === true
  const running = state === "running" && !notSent
  const tick = useTicking(running)
  const elapsed =
    running && info ? elapsedLabel(tick - Date.parse(info.updated_at)) : null
  const strip = info?.task ? info : null
  // The work's own card says where it stands now, its buttons with it: the
  // board's next step for its task in review — [Merge…], [Review], [Open
  // on the board] — whatever it stands at, so the task's details it opened
  // stay open as it moves on ([Review] not while a check is on it) — a
  // follow-up's too when it is drawn as a card, the one carrying the work;
  // not in a line's bubble.
  const boardNext = strip != null && !bare ? strip : null
  // Stopped before any news: who stopped it, as its stop card says.
  const stopped =
    info?.state === "canceled" && info.stopped_by
      ? stoppedWords(info.stopped_by, info.stop_reason, agentName)
      : null
  const chip = (
    <span className="inline-flex shrink-0 items-center gap-1.5">
      {elapsed ? (
        <span className="text-xs text-muted-foreground tabular-nums">
          {elapsed}
        </span>
      ) : null}
      {notSent ? (
        <StateChip state="failed">{t("notSent")}</StateChip>
      ) : info?.task ? (
        <LadderChip ladder={info.ladder} pr={info.task.pr} />
      ) : (
        <DispatchStateChip state={state} />
      )}
    </span>
  )
  const card = (
    <CardMessage tone="sky" data-pa-event-card data-pa-work-card>
      <WorkRow
        head
        mode={mode}
        title={title}
        meta={meta({ by, mode, folder: info?.folder_name ?? null })}
        chip={chip}
        onOpen={null}
      />
      <SheetPart className="flex flex-col gap-2.5 empty:hidden">
        {handoff ? <HandoffSummary handoff={handoff} /> : null}
        {sent ? (
          <LabeledRows>
            <LabeledRow label={t("followupText")} data-pa-followup-text>
              <p className="leading-5 break-words whitespace-pre-line text-foreground">
                {sent}
              </p>
            </LabeledRow>
          </LabeledRows>
        ) : null}
        {sendError ? (
          <p
            className="text-xs break-words text-red-600 dark:text-red-400"
            data-pa-followup-error
          >
            {sendError}
          </p>
        ) : null}
        {/* Where the work stands is its own card's — in a line's bubble; a
            follow-up drawn as a card is the one that says it. */}
        {strip && !(followup && bare) ? (
          <TaskStrip d={strip} folder={false} />
        ) : null}
        {stopped && !(followup && bare) ? (
          <p
            className="text-xs break-words text-muted-foreground"
            data-pa-stopped-by={info?.stopped_by}
          >
            {stopped}
          </p>
        ) : null}
      </SheetPart>
      <EventActions
        // In a line's bubble: [Stop] on the work alone — the task card's
        // ways in and [Ignore] are the work's own card's.
        strip={followup && bare ? null : strip}
        live={info ?? null}
        next={boardNext}
        review={boardNext != null && boardNext.ladder !== "checking"}
        work={bare ? null : (info ?? null)}
        open={canOpenWork(target) ? () => openWork(target) : null}
      />
    </CardMessage>
  )
  if (bare) return card
  return (
    <MessageRow
      rowId={row.id}
      side="start"
      gap={item.gap}
      tail={item.tail}
      roomy
      // Quoted, the work is its news's or the reply that handed it out.
      actions={{ rowId: row.id, text: title, at: row.created_at, quote: false }}
    >
      {card}
    </MessageRow>
  )
}
