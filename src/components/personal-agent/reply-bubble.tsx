"use client"

/**
 * One turn of the assistant: a bubble on the left, top to bottom — the
 * quote it answers (unless that is the message right above), its step slot
 * (the step it is on while it runs; its last text once it ended), the
 * prompt it waits on while it does, the answers the owner gave as quiet
 * lines, the work it handed out (as pills), and how it ended when that was
 * not plainly. What each part shows comes from `replyView` alone. Whatever
 * comes first sits right under the bubble's top padding, as much as the
 * last sits over its bottom: a turn that ended with no text reads centred.
 * While it is written, its actions (on hover) can stop it.
 */

import { Fragment, memo, useMemo, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  Brain,
  CircleAlert,
  CircleCheck,
  CornerDownRight,
  Newspaper,
  Repeat,
  RotateCcw,
  Square,
  Sunset,
} from "lucide-react"
import { toast } from "sonner"

import { MessageResponse } from "@/components/ai-elements/message"
import { useLiveReply, type LiveTurn } from "@/contexts/personal-agent-context"
import { personalAgentResend } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { useBotId } from "@/contexts/personal-agent-context"
import type { ReplyMemory, ReplyText, TimelineRow } from "@/lib/types"
import { cn } from "@/lib/utils"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import { DispatchAttachments } from "./dispatch-attachments"
import { BlockingPrompts } from "./live-turn"
import {
  partEntries,
  replyState,
  stepEntries,
  turnMarkOf,
  type MessageItem,
  type StepEntry,
} from "./message-items"
import { bubbleCorners, MessageCornersContext } from "./message-corners"
import { MessageRow } from "./message-row"
import { PaReplyScope } from "./pa-card-scope"
import { QuoteBar } from "./quote-bar"
import {
  answeredLines,
  replyView,
  type AnsweredLine,
  type ReplyEnding,
  type SlotView,
} from "./reply-view"
import {
  conclusionOf,
  isSilentMark,
  silentSoFar,
  textsIn,
  turnTexts,
  type TurnPart,
} from "./turn-texts"
import {
  AGENT_SURFACE,
  BUBBLE_MARKDOWN,
  CardMessage,
  INSET_HOVER,
  MARKDOWN_LIST_ROOM,
  SheetPart,
  usePageScope,
} from "./shared"
import { isChoiceQuestionRow, QuestionChoiceCard } from "./question-choice-card"
import { replyPieces } from "./reply-split"
import { StepSlot } from "./step-slot"
import { TidyLines, tidyRowsOf } from "./tidy-lines"

type ReplyItem = Extract<MessageItem, { kind: "reply" }>

function Answered({ line }: { line: AnsweredLine }) {
  const t = useTranslations("PersonalAgent.reply")
  const text =
    line.kind === "permission"
      ? t("answeredPermission", { option: line.text })
      : line.kind === "question"
        ? t("answeredQuestion", { answer: line.text })
        : line.kind === "skipped"
          ? t("answeredSkipped")
          : t(`answeredPlan.${line.text}` as "answeredPlan.approve")
  return (
    <p
      data-row-id={line.rowId}
      className="mt-1.5 text-xs text-muted-foreground"
    >
      {text}
    </p>
  )
}

function Ending({ ending }: { ending: ReplyEnding }) {
  const t = useTranslations("PersonalAgent.reply")
  const why = (w: string | null) =>
    w && ["connection", "overflow", "rejected", "error", "restart"].includes(w)
      ? t(`why.${w}` as "why.connection")
      : null
  let text: string
  let tone = "text-muted-foreground"
  let Icon = CircleAlert
  switch (ending.kind) {
    case "stopped":
      text = t("stopped")
      Icon = Square
      break
    case "error":
      text = t("errorMidway", { error: ending.detail ?? "" })
      tone = "text-red-700 dark:text-red-300"
      break
    case "interrupted":
      if (ending.why === "preempted" || ending.why === "switch") {
        // It stopped so the owner's message could go first, or to start
        // over where they moved the assistant: nothing went wrong, so no
        // warning colour.
        text = t(ending.why)
        Icon = CornerDownRight
        break
      }
      text = t("interrupted", {
        reason: why(ending.why) ?? ending.detail ?? t("why.unknown"),
      })
      tone = "text-amber-700 dark:text-amber-300"
      break
    case "truncated":
      text = t("truncated")
      tone = "text-amber-700 dark:text-amber-300"
      break
  }
  // On the text's 20px line: a reply that ended with nothing else is as
  // tall as one line of text.
  return (
    <p
      className={cn("mt-1.5 flex items-start gap-1.5 text-xs leading-5", tone)}
    >
      <Icon className="mt-1 size-3 shrink-0" aria-hidden />
      <span className="min-w-0 break-words">{text}</span>
    </p>
  )
}

/** A routine's run the owner started that found nothing new (6.9): said,
 *  where a run that came round by itself shows nothing. */
function NothingNew() {
  const t = useTranslations("PersonalAgent.reply")
  return (
    <p
      className="mt-1.5 flex items-start gap-1.5 text-xs leading-5 text-muted-foreground"
      data-pa-reply-nothing-new
    >
      <CircleCheck className="mt-1 size-3 shrink-0" aria-hidden />
      <span className="min-w-0 break-words">{t("nothingNew")}</span>
    </p>
  )
}

function Resend({ ids }: { ids: number[] }) {
  const t = useTranslations("PersonalAgent.reply")
  const botId = useBotId()
  const [busy, setBusy] = useState(false)
  return (
    <button
      type="button"
      className={cn(
        "mt-1.5 inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-xs text-foreground/80 transition-colors hover:text-foreground disabled:opacity-50",
        INSET_HOVER
      )}
      disabled={busy}
      onClick={async () => {
        setBusy(true)
        try {
          // One after another, so they queue in their own order.
          for (const id of ids) await personalAgentResend(id, botId)
        } catch (e) {
          toast.error(toErrorMessage(e))
        } finally {
          setBusy(false)
        }
      }}
    >
      <RotateCcw className="size-3" aria-hidden />
      {t("resend", { count: ids.length })}
    </button>
  )
}

/** A request of this turn's that could not be filed under one input: the
 *  inputs the turn was working on, and where each came from. */
function RequestInputs({ rows }: { rows: ReplyItem["attached"] }) {
  const t = useTranslations("PersonalAgent.reply")
  const pending = rows.find(
    (r) =>
      (r.kind === "question" || r.kind === "permission") &&
      r.data?.state === "pending" &&
      Array.isArray(r.data?.inputs)
  )
  if (!pending) return null
  const list = (pending.data?.inputs as unknown[])
    .filter(
      (x): x is Record<string, unknown> => x != null && typeof x === "object"
    )
    .map((x) => {
      const ref = typeof x.ref === "string" ? x.ref : ""
      const bot =
        x.origin_bot && typeof x.origin_bot === "object"
          ? (x.origin_bot as Record<string, unknown>)
          : null
      const name = typeof bot?.name === "string" ? bot.name : null
      return name ? `${ref} (${name})` : ref
    })
  return (
    <p className="mt-1.5 text-xs break-words text-muted-foreground">
      {t("requestInputs", { list: list.join(", ") })}
    </p>
  )
}

function routineOf(
  v: unknown
): { id: number | null; title: string; seq: number | null } | null {
  if (!v || typeof v !== "object") return null
  const r = v as { id?: unknown; title?: unknown; seq?: unknown }
  if (typeof r.title !== "string" || !r.title) return null
  return {
    id: typeof r.id === "number" ? r.id : null,
    title: r.title,
    seq: typeof r.seq === "number" ? r.seq : null,
  }
}

/** The entries of its memory a reply used (7.7). */
function memoriesOf(v: unknown): ReplyMemory[] {
  return Array.isArray(v)
    ? v.filter(
        (m): m is ReplyMemory =>
          m != null &&
          typeof m === "object" &&
          typeof (m as ReplyMemory).name === "string" &&
          (m as ReplyMemory).name.startsWith("memory/") &&
          typeof (m as ReplyMemory).title === "string"
      )
    : []
}

/** "Memory used: Release days · Your hours" under a reply — each opens
 *  that entry on the persona page (7.7). */
function UsedMemory({ memories }: { memories: ReplyMemory[] }) {
  const t = useTranslations("PersonalAgent.memory")
  const openBotPage = usePersonalAgentUi((s) => s.openBotPage)
  if (memories.length === 0) return null
  return (
    <p
      className="mt-1.5 flex flex-wrap items-center gap-x-1 text-xs text-muted-foreground"
      data-pa-reply-memories
    >
      <Brain className="size-3 shrink-0" aria-hidden />
      <span>{t("used")}</span>
      {memories.map((m, i) => (
        <Fragment key={m.name}>
          {i > 0 ? <span aria-hidden>·</span> : null}
          <button
            type="button"
            className="min-w-0 truncate underline-offset-2 hover:text-foreground hover:underline"
            title={m.name}
            data-pa-reply-memory={m.name}
            onClick={() => openBotPage("persona", { entry: m.name })}
          >
            {m.title || m.name}
          </button>
        </Fragment>
      ))}
    </p>
  )
}

/** The tidy-ups a morning brief shows under it (7.7). */
function tidiedOf(v: unknown): unknown {
  return v && typeof v === "object" ? (v as { tidied?: unknown }).tidied : null
}

/** The morning brief or the wrap-up a reply is (6.4, 6.5). */
function briefOf(v: unknown): "brief" | "wrap" | null {
  if (!v || typeof v !== "object") return null
  const kind = (v as { kind?: unknown }).kind
  return kind === "brief" || kind === "wrap" ? kind : null
}

/**
 * One thing a message draws, in its order: in its bubble — words, the work
 * handed out, what it asks and was answered — a card of its own (`card`),
 * or a small line about the message (`line`: memory it used, how it
 * ended), in the bubble before it or, after a card, bare under that card.
 */
interface Block {
  key: string
  place: "bubble" | "card" | "line"
  /** It may draw nothing (a prompt the agent is not parked on): a bubble
   *  of nothing else hides then. */
  optional?: boolean
  /** Drawn; `first`: the first in its bubble, no room over it. */
  draw: (first: boolean) => ReactNode
}

interface Piece {
  kind: "bubble" | "card" | "lines"
  blocks: Block[]
}

/** A message's blocks as what draws them: the blocks of a stretch with no
 *  card in it one bubble; each card on its own, as wide as the column;
 *  small lines after a card bare under it. */
function piecesOf(blocks: readonly Block[]): Piece[] {
  const out: Piece[] = []
  for (const b of blocks) {
    const last = out[out.length - 1] as Piece | undefined
    if (b.place === "card") {
      out.push({ kind: "card", blocks: [b] })
    } else if (
      last &&
      (last.kind === "bubble" || (b.place === "line" && last.kind === "lines"))
    ) {
      last.blocks.push(b)
    } else {
      out.push({
        kind: b.place === "line" && last?.kind === "card" ? "lines" : "bubble",
        blocks: [b],
      })
    }
  }
  return out
}

/**
 * A message's pieces, one under another in its frame, as far apart as
 * messages on one side are: its bubbles as wide as what they say (the
 * frame is the column's share once a card is in it); its cards the
 * column's share, their own margins gone — the pieces space themselves.
 * Bubbles and cards alike take a bubble's corners, the round one at the
 * foot only the last's (the small lines under a card are no surface).
 * What it is of and what it answers (`head`) go in its first bubble, or
 * as small lines over its first card. Nothing at all: one bubble.
 */
function drawPieces({
  blocks,
  head,
  tail,
  live,
  said = false,
}: {
  blocks: readonly Block[]
  head: ReactNode
  tail: boolean
  /** It is being written: read out as it comes. */
  live: boolean
  /** A part of a turn that is not its reply's (`SaidBubble`). */
  said?: boolean
}): ReactNode {
  const found = piecesOf(blocks)
  const pieces: Piece[] =
    found.length > 0 ? found : [{ kind: "bubble", blocks: [] }]
  const busy = live
    ? { "aria-live": "polite" as const, "aria-busy": true }
    : undefined
  // The one that closes the run, when the message does: the last bubble or
  // card — the small lines under a card come after it.
  let closing = -1
  if (tail) {
    for (let i = pieces.length - 1; i >= 0; i--) {
      if (pieces[i].kind !== "lines") {
        closing = i
        break
      }
    }
  }
  return (
    <>
      {head && pieces[0].kind !== "bubble" ? (
        // On no bubble: the surfaces under a card's (its quote's).
        <div data-pa-bare data-pa-message-head className="min-w-0">
          <MessageCornersContext.Provider value={null}>
            {head}
          </MessageCornersContext.Provider>
        </div>
      ) : null}
      {pieces.map((p, i) => {
        // A card by its own key; a bubble, and the lines under a card, by
        // the card before them (none: the first): what is in one may come
        // and go — a pill making way for its news, a bubble of nothing
        // else gone with it — without making the others anew, and whatever
        // is being typed in them with them.
        const before = pieces
          .slice(0, i)
          .reverse()
          .find((q) => q.kind === "card")
        const key =
          p.kind === "card"
            ? `card:${p.blocks[0].key}`
            : `${p.kind}:${before ? before.blocks[0].key : ""}`
        const gap = i > 0 && p.kind !== "lines" && "mt-1"
        const items = p.blocks.map((b, j) => (
          <Fragment key={b.key}>{b.draw(j === 0)}</Fragment>
        ))
        if (p.kind === "card") {
          return (
            <div
              key={key}
              data-bubble
              data-pa-bare
              data-pa-said={said || undefined}
              className={cn(
                "w-full min-w-0 text-sm break-words text-foreground [&_[data-json-render]]:my-0",
                gap
              )}
              {...busy}
            >
              {/* Its card (a json-render card, the tidy-ups) takes the
                  message's corners, as a bubble here would. */}
              <MessageCornersContext.Provider
                value={{ side: "start", tail: i === closing }}
              >
                {items}
              </MessageCornersContext.Provider>
            </div>
          )
        }
        if (p.kind === "lines") {
          return (
            <div key={key} data-pa-bare className="min-w-0">
              <MessageCornersContext.Provider value={null}>
                {items}
              </MessageCornersContext.Provider>
            </div>
          )
        }
        return (
          <div
            key={key}
            data-bubble
            data-pa-said={said || undefined}
            className={cn(
              AGENT_SURFACE,
              bubbleCorners("start", i === closing),
              // As wide as what it says, and no wider than the message's
              // share of the column, beside its others too: a line that
              // does not wrap (a quote's title, a long name in code) must
              // not widen it past the column.
              "w-fit max-w-full min-w-0 p-3 text-sm break-words text-foreground [&>:first-child]:mt-0",
              gap,
              // Made of what may draw nothing, and nothing drawn: none.
              p.blocks.length > 0 &&
                p.blocks.every((b) => b.optional) &&
                "[&:not(:has(>:not(:empty)))]:hidden"
            )}
            {...busy}
          >
            <MessageCornersContext.Provider value={null}>
              {i === 0 ? head : null}
              {items}
            </MessageCornersContext.Provider>
          </div>
        )
      })}
    </>
  )
}

/**
 * What a part of a turn draws, in the order it came (`partEntries`): every
 * run's words — keyed by its reply, its ordinal and which of its pieces, so
 * a run that grows, and the same run settling, stay one element — its
 * cards each a card of its own (`replyPieces`), and the work handed out
 * between runs as pills, each group with its own "N more". Only the
 * conclusion's cards act (while it runs: its latest run's, whose buttons
 * wait); what the turn said on the way is drawn read-only — its conclusion
 * may have put it right.
 */
function partBlocks({
  row,
  entries,
  running,
  latest,
  readOnly = false,
  drawRow,
}: {
  row: TimelineRow | null
  entries: readonly StepEntry[]
  running: boolean
  /** The turn's latest run, while it runs: it streams. */
  latest: number | null
  /** None of them the conclusion (a part not the reply's). */
  readOnly?: boolean
  /** What a question or permission request in it draws (a turn laid out
   *  by step), where it came; none: nothing. */
  drawRow?: (row: TimelineRow) => Block | null
}): Block[] {
  const conclusion = row ? conclusionOf(row) : null
  const out: Block[] = []
  for (const e of entries) {
    if (e.kind === "row") {
      const block = drawRow?.(e.row)
      if (block) out.push(block)
      continue
    }
    if (e.kind === "pills") {
      out.push({
        key: `p${e.group}`,
        place: "bubble",
        draw: () => <DispatchAttachments rows={e.rows} group={e.group} />,
      })
      continue
    }
    const t = e.run
    const streaming = running && t.n === latest
    const acts = !readOnly && (running ? t.n === latest : t.n === conclusion)
    replyPieces(t.text).forEach((piece, j) => {
      out.push({
        key: `${row?.id}:${t.n}:${j}`,
        place: piece.kind === "card" ? "card" : "bubble",
        draw: (first) => (
          <div
            data-pa-run={t.n}
            className={cn(piece.kind === "text" && !first && "mt-2")}
          >
            <PaReplyScope row={row} running={running} readOnly={!acts}>
              <MessageResponse
                className={cn("text-sm", MARKDOWN_LIST_ROOM, BUBBLE_MARKDOWN)}
                mode={streaming ? "streaming" : undefined}
                parseIncompleteMarkdown={streaming ? true : undefined}
              >
                {piece.text}
              </MessageResponse>
            </PaReplyScope>
          </div>
        ),
      })
    })
  }
  return out
}

/** The runs part `part` of reply `row`'s turn draws, from every copy the
 *  page has of it (`turnTexts`): a routine's "nothing to say" as it
 *  streams in is not one (6.9). `latest`: the turn's latest run while it
 *  runs. */
function usePartTexts(
  row: TimelineRow | null,
  part: TurnPart,
  heard: LiveTurn | undefined
): { texts: ReplyText[]; latest: number | null } {
  return useMemo(() => {
    if (!row) return { texts: [], latest: null }
    const all = turnTexts(row, heard, part.lines)
    const running = replyState(row) === "running"
    const last = all[all.length - 1]
    // The "nothing to say" mark is no words: in a reply that said it
    // (`silent`), nor while it may still be on its way.
    const silent = replyState(row) === "silent"
    const shown = all.filter(
      (t) =>
        !(silent && isSilentMark(t.text)) &&
        !(running && t === last && silentSoFar(t.text))
    )
    return {
      texts: textsIn(shown, part),
      latest: running ? (last?.n ?? null) : null,
    }
  }, [row, heard, part])
}

export function ReplyBubble({ item }: { item: ReplyItem }) {
  // Every bubble hears the replies in flight; only the one whose words came
  // is drawn again.
  return <ReplyBubbleBody item={item} heard={useLiveReply(item.row?.id)} />
}

const ReplyBubbleBody = memo(function ReplyBubbleBody({
  item,
  heard,
}: {
  item: ReplyItem
  /** Its reply in flight, as last heard. */
  heard: LiveTurn | undefined
}) {
  const tr = useTranslations("PersonalAgent.routines")
  const tb = useTranslations("PersonalAgent.brief")
  const scope = usePageScope()
  const row = item.row
  const view = useMemo(
    () =>
      replyView({
        row,
        live: heard ? heard.current : undefined,
        attached: item.attached,
        owners: item.owners,
        pills: item.pills,
      }),
    [row, heard, item.attached, item.owners, item.pills]
  )
  const { texts, latest } = usePartTexts(row, item.part, heard)
  // Its runs and the work handed out between them, in the order they came;
  // work its turn handed out at no recorded step comes after the answers,
  // as it always did.
  const entries = partEntries(
    texts,
    item.partPills.filter((r) => turnMarkOf(r) != null),
    item.pills
  )
  const unplaced = item.pills.filter((r) => turnMarkOf(r) == null)
  const unplacedGroup =
    item.partPills.find((r) => turnMarkOf(r) == null)?.id ?? null
  const liveTurn = view.running && row != null && row.id === scope.liveRowId
  // While the turn runs, the bubble holds only what it wrote: the other
  // steps are the status line's (10.7). With nothing written yet, there is
  // no bubble at all — unless the turn asks the owner something here.
  const asks = item.attached.some(
    (r) =>
      (r.kind === "question" || r.kind === "permission") &&
      r.data?.state === "pending"
  )
  if (
    view.running &&
    texts.length === 0 &&
    !asks &&
    view.answered.length === 0 &&
    view.dispatches.length === 0
  ) {
    return null
  }
  // Ended without a word anywhere in its turn: what it did instead.
  const note: SlotView | null =
    !view.running && view.slot?.kind === "note" && texts.length === 0
      ? view.slot
      : null
  const copyText =
    !view.running && texts.length > 0
      ? texts.map((t) => t.text).join("\n\n")
      : null
  // The brain's own questions, as choice cards in the bubble (10.7).
  const questionRows = item.attached.filter(isChoiceQuestionRow)
  const questionsShown = new Set(
    questionRows.map((r) => r.ref_id).filter((id): id is string => !!id)
  )
  // The morning brief or the wrap-up it is (6.4, 6.5).
  const brief = briefOf(row?.data?.brief)
  const tidied = tidyRowsOf(tidiedOf(row?.data?.brief))
  const BriefIcon = brief === "wrap" ? Sunset : Newspaper
  const memories = !view.running ? memoriesOf(row?.data?.memories) : []
  // What it draws, in order: its runs — their words in its bubble, each
  // card a message of its own under them — then what it asked and was
  // answered, the work it handed out at no recorded step (after the
  // answers, as it always did), the small lines about it, and last
  // night's tidy-ups under a brief, a card of their own.
  const blocks: Block[] = partBlocks({
    row,
    entries,
    running: view.running,
    latest,
  })
  if (note) {
    blocks.push({
      key: "note",
      place: "bubble",
      draw: () => <StepSlot view={note} running={false} row={row} />,
    })
  }
  if (liveTurn && !scope.readOnly && scope.connectionId && scope.agentType) {
    const { connectionId, agentType } = scope
    blocks.push({
      key: "prompts",
      place: "bubble",
      optional: true,
      draw: () => (
        <div data-pa-prompts className="mt-2 flex flex-col gap-2 empty:hidden">
          <BlockingPrompts
            connectionId={connectionId}
            agentType={agentType}
            questionsShown={questionsShown}
          />
        </div>
      ),
    })
  }
  for (const r of questionRows) {
    blocks.push({
      key: `q${r.id}`,
      place: "bubble",
      draw: () => <QuestionChoiceCard row={r} live={liveTurn} />,
    })
  }
  if (liveTurn) {
    blocks.push({
      key: "inputs",
      place: "bubble",
      optional: true,
      draw: () => <RequestInputs rows={item.attached} />,
    })
  }
  for (const line of view.answered) {
    blocks.push({
      key: `a${line.rowId}`,
      place: "bubble",
      draw: () => <Answered line={line} />,
    })
  }
  if (unplaced.length > 0) {
    blocks.push({
      key: "unplaced",
      place: "bubble",
      draw: () => <DispatchAttachments rows={unplaced} group={unplacedGroup} />,
    })
  }
  if (memories.length > 0) {
    blocks.push({
      key: "memories",
      place: "line",
      draw: () => <UsedMemory memories={memories} />,
    })
  }
  if (row && replyState(row) === "silent") {
    blocks.push({
      key: "nothing-new",
      place: "line",
      draw: () => <NothingNew />,
    })
  }
  if (view.ending) {
    const ending = view.ending
    blocks.push({
      key: "ending",
      place: "line",
      draw: () => <Ending ending={ending} />,
    })
  }
  if (view.resend.length > 0 && !scope.readOnly) {
    const ids = view.resend
    blocks.push({
      key: "resend",
      place: "line",
      draw: () => <Resend ids={ids} />,
    })
  }
  if (brief === "brief" && !view.running && tidied.length > 0) {
    blocks.push({
      key: "tidied",
      place: "card",
      draw: () => <TidyLines framed rows={tidied} />,
    })
  }
  // The routine it reports for (6.9): its report a card of its own — the
  // routine and which run its header, what it says under it, whole — as
  // the other news codeg brings is; a report that holds a card is drawn
  // as any reply is, the routine a small line over it.
  const routine = routineOf(row?.data?.routine)
  const routineCard = routine != null && !blocks.some((b) => b.place === "card")
  const routineWords = routine
    ? tr("reply", { title: routine.title, seq: routine.seq ?? 1 })
    : null
  const showQuote = item.quote && row?.reply_to != null && !item.quotesPrevious
  const quote =
    brief || (routine && !routineCard) || showQuote ? (
      <>
        {brief ? (
          <p
            className="mb-1.5 flex items-center gap-1 text-xs text-muted-foreground"
            data-pa-reply-brief={brief}
          >
            <BriefIcon className="size-3 shrink-0" aria-hidden />
            <span className="min-w-0 truncate">
              {tb(brief === "wrap" ? "replyWrap" : "replyBrief")}
            </span>
          </p>
        ) : null}
        {routine && !routineCard ? (
          <p
            className="mb-1.5 flex items-center gap-1 text-xs text-muted-foreground"
            data-pa-reply-routine={routine.id ?? ""}
          >
            <Repeat className="size-3 shrink-0" aria-hidden />
            <span className="min-w-0 truncate">{routineWords}</span>
          </p>
        ) : null}
        {showQuote ? (
          <QuoteBar targetId={row.reply_to!} tone="light" className="mb-2" />
        ) : null}
      </>
    ) : null
  return (
    <MessageRow
      rowId={item.anchor.id}
      side="start"
      gap={item.gap}
      tail={item.tail}
      actions={{
        rowId: row?.id ?? item.anchor.id,
        text: copyText,
        at: (row ?? item.anchor).created_at,
        durationMs: view.durationMs,
        live: liveTurn,
        // A run that found nothing new is no message to answer.
        quote: row && replyState(row) === "silent" ? false : undefined,
      }}
    >
      {routineCard ? (
        <CardMessage
          tone="teal"
          data-pa-reply-routine-card={routine.id ?? ""}
          aria-live={liveTurn ? "polite" : undefined}
          aria-busy={liveTurn || undefined}
          head={
            <>
              <Repeat aria-hidden />
              <span
                className="min-w-0 truncate"
                data-pa-reply-routine={routine.id ?? ""}
              >
                {routineWords}
              </span>
            </>
          }
        >
          <SheetPart className="break-words text-foreground [&>:first-child]:mt-0">
            {quote}
            {blocks.map((b, j) => (
              <Fragment key={b.key}>{b.draw(j === 0)}</Fragment>
            ))}
          </SheetPart>
        </CardMessage>
      ) : (
        drawPieces({ blocks, head: quote, tail: item.tail, live: liveTurn })
      )}
    </MessageRow>
  )
})

type SaidItem = Extract<MessageItem, { kind: "said" }>

/**
 * A part of a turn that is not its reply's (P6): what the turn said, and
 * the work it handed out, between the lines it wrote to other assistants —
 * where it said it. Its bubble, each card it drew a message of its own
 * under it, read-only (the conclusion is the reply's). Its pills all made
 * way and nothing said: drawn empty, so the lines round it stay apart. Its
 * actions copy it, with no quote — it is no message of its own.
 */
export function SaidBubble({ item }: { item: SaidItem }) {
  return <SaidBubbleBody item={item} heard={useLiveReply(item.reply.id)} />
}

/** As `ReplyBubbleBody`: drawn again for its own reply's words only. */
const SaidBubbleBody = memo(function SaidBubbleBody({
  item,
  heard,
}: {
  item: SaidItem
  heard: LiveTurn | undefined
}) {
  const { texts, latest } = usePartTexts(item.reply, item.part, heard)
  const entries = partEntries(texts, item.partPills, item.pills)
  const running = replyState(item.reply) === "running"
  if (texts.length === 0 && item.pills.length === 0) return null
  const text = texts.map((t) => t.text).join("\n\n")
  const blocks = partBlocks({
    row: item.reply,
    entries,
    running,
    latest,
    // Its runs are all on the way: none is the conclusion.
    readOnly: true,
  })
  const quote =
    item.quote && item.reply.reply_to != null && !item.quotesPrevious ? (
      <QuoteBar targetId={item.reply.reply_to} tone="light" className="mb-2" />
    ) : null
  return (
    <MessageRow
      side="start"
      gap={item.gap}
      tail={item.tail}
      actions={{
        rowId: item.row.id,
        text: text || null,
        at: item.row.created_at,
        quote: false,
      }}
    >
      {drawPieces({
        blocks,
        head: quote,
        tail: item.tail,
        live: false,
        said: true,
      })}
    </MessageRow>
  )
})

type PartItem = Extract<MessageItem, { kind: "part" }>

/**
 * A part of a turn laid out by step (`part`): its runs, and what it asked,
 * was answered and handed out as pills there, in the order they came — a
 * question's card, an answer's quiet line, a group of pills between the
 * runs. The conclusion's part also draws what the reply says of the whole
 * turn: what it did when it wrote nothing, the prompts it waits on while it
 * runs, the memory it used, how it ended, the messages to send again, a
 * brief's tidy-ups and a routine's head; its runs alone act. One element
 * whichever part is the conclusion: that is only what it draws.
 */
export function PartBubble({ item }: { item: PartItem }) {
  return <PartBubbleBody item={item} heard={useLiveReply(item.row.id)} />
}

const PartBubbleBody = memo(function PartBubbleBody({
  item,
  heard,
}: {
  item: PartItem
  heard: LiveTurn | undefined
}) {
  const tr = useTranslations("PersonalAgent.routines")
  const tb = useTranslations("PersonalAgent.brief")
  const scope = usePageScope()
  const row = item.row
  const conclusion = item.conclusion
  // What the reply says of the whole turn: whether it runs, how it ended,
  // what it did instead of text.
  const view = useMemo(
    () =>
      replyView({
        row,
        live: heard ? heard.current : undefined,
        attached: item.attached,
        owners: item.owners,
        pills: [],
      }),
    [row, heard, item.attached, item.owners]
  )
  const { texts, latest } = usePartTexts(row, item.part, heard)
  const entries = stepEntries(texts, item.members)
  const answered = useMemo(
    () => new Map(answeredLines(item.members).map((a) => [a.rowId, a])),
    [item.members]
  )
  // The turn being written on the page's connection: what it asks is
  // answered here, in whichever part it came.
  const turnLive = view.running && row.id === scope.liveRowId
  const liveTurn = conclusion && turnLive
  const prompting =
    turnLive && !scope.readOnly && scope.connectionId && scope.agentType
      ? { connectionId: scope.connectionId, agentType: scope.agentType }
      : null
  const asks = item.attached.some(
    (r) =>
      (r.kind === "question" || r.kind === "permission") &&
      r.data?.state === "pending"
  )
  if (view.running && entries.length === 0 && !(conclusion && asks)) {
    return null
  }
  // The turn's questions as choice cards where they came (10.7); the
  // prompts still on the connection leave them out.
  const questionsShown = new Set(
    item.attached
      .filter(isChoiceQuestionRow)
      .map((r) => r.ref_id)
      .filter((id): id is string => !!id)
  )
  // The requests the turn's rows record: each drawn in its own part.
  const recorded = new Set(
    item.attached
      .filter((r) => r.kind === "question" || r.kind === "permission")
      .map((r) => r.ref_id)
      .filter((id): id is string => !!id)
  )
  const drawRow = (r: TimelineRow): Block | null => {
    if (isChoiceQuestionRow(r)) {
      return {
        key: `q${r.id}`,
        place: "bubble",
        draw: () => <QuestionChoiceCard row={r} live={turnLive} />,
      }
    }
    // Still waiting on the connection: its prompt, here.
    if (r.data?.state === "pending" && r.ref_id && prompting) {
      const only = new Set([r.ref_id])
      const { connectionId, agentType } = prompting
      return {
        key: `w${r.id}`,
        place: "bubble",
        optional: true,
        draw: () => (
          <div
            data-pa-prompts
            className="mt-2 flex flex-col gap-2 empty:hidden"
          >
            <BlockingPrompts
              connectionId={connectionId}
              agentType={agentType}
              questionsShown={questionsShown}
              only={only}
              anchor={r.id}
            />
          </div>
        ),
      }
    }
    const line = answered.get(r.id)
    if (!line) return null
    return {
      key: `a${r.id}`,
      place: "bubble",
      draw: () => <Answered line={line} />,
    }
  }
  const blocks: Block[] = partBlocks({
    row,
    entries,
    running: view.running,
    latest,
    readOnly: !conclusion,
    drawRow,
  })
  const copyText =
    !view.running && texts.length > 0
      ? texts.map((t) => t.text).join("\n\n")
      : null
  const brief = conclusion ? briefOf(row.data?.brief) : null
  const tidied = tidyRowsOf(tidiedOf(row.data?.brief))
  const BriefIcon = brief === "wrap" ? Sunset : Newspaper
  const routine = conclusion ? routineOf(row.data?.routine) : null
  if (conclusion) {
    // Ended without a word in it: what it did instead.
    if (!view.running && view.slot?.kind === "note" && texts.length === 0) {
      const note = view.slot
      blocks.push({
        key: "note",
        place: "bubble",
        draw: () => <StepSlot view={note} running={false} row={row} />,
      })
    }
    if (liveTurn && prompting) {
      const { connectionId, agentType } = prompting
      blocks.push({
        key: "prompts",
        place: "bubble",
        optional: true,
        draw: () => (
          <div
            data-pa-prompts
            className="mt-2 flex flex-col gap-2 empty:hidden"
          >
            <BlockingPrompts
              connectionId={connectionId}
              agentType={agentType}
              questionsShown={questionsShown}
              except={recorded}
            />
          </div>
        ),
      })
    }
    if (liveTurn) {
      blocks.push({
        key: "inputs",
        place: "bubble",
        optional: true,
        draw: () => <RequestInputs rows={item.attached} />,
      })
    }
    const memories = !view.running ? memoriesOf(row.data?.memories) : []
    if (memories.length > 0) {
      blocks.push({
        key: "memories",
        place: "line",
        draw: () => <UsedMemory memories={memories} />,
      })
    }
    if (replyState(row) === "silent") {
      blocks.push({
        key: "nothing-new",
        place: "line",
        draw: () => <NothingNew />,
      })
    }
    if (view.ending) {
      const ending = view.ending
      blocks.push({
        key: "ending",
        place: "line",
        draw: () => <Ending ending={ending} />,
      })
    }
    if (view.resend.length > 0 && !scope.readOnly) {
      const ids = view.resend
      blocks.push({
        key: "resend",
        place: "line",
        draw: () => <Resend ids={ids} />,
      })
    }
    if (brief === "brief" && !view.running && tidied.length > 0) {
      blocks.push({
        key: "tidied",
        place: "card",
        draw: () => <TidyLines framed rows={tidied} />,
      })
    }
  }
  const routineCard = routine != null && !blocks.some((b) => b.place === "card")
  const routineWords = routine
    ? tr("reply", { title: routine.title, seq: routine.seq ?? 1 })
    : null
  const showQuote = item.quote && row.reply_to != null && !item.quotesPrevious
  const quote =
    brief || (routine && !routineCard) || showQuote ? (
      <>
        {brief ? (
          <p
            className="mb-1.5 flex items-center gap-1 text-xs text-muted-foreground"
            data-pa-reply-brief={brief}
          >
            <BriefIcon className="size-3 shrink-0" aria-hidden />
            <span className="min-w-0 truncate">
              {tb(brief === "wrap" ? "replyWrap" : "replyBrief")}
            </span>
          </p>
        ) : null}
        {routine && !routineCard ? (
          <p
            className="mb-1.5 flex items-center gap-1 text-xs text-muted-foreground"
            data-pa-reply-routine={routine.id ?? ""}
          >
            <Repeat className="size-3 shrink-0" aria-hidden />
            <span className="min-w-0 truncate">{routineWords}</span>
          </p>
        ) : null}
        {showQuote ? (
          <QuoteBar targetId={row.reply_to!} tone="light" className="mb-2" />
        ) : null}
      </>
    ) : null
  return (
    <MessageRow
      rowId={conclusion ? row.id : undefined}
      side="start"
      gap={item.gap}
      tail={item.tail}
      actions={{
        rowId: row.id,
        text: copyText,
        at: row.created_at,
        durationMs: conclusion ? view.durationMs : null,
        live: liveTurn,
        // Only the conclusion is the message to answer; a run that found
        // nothing new is none.
        quote: !conclusion || replyState(row) === "silent" ? false : undefined,
      }}
    >
      {routineCard ? (
        <CardMessage
          tone="teal"
          data-pa-reply-routine-card={routine.id ?? ""}
          aria-live={liveTurn ? "polite" : undefined}
          aria-busy={liveTurn || undefined}
          head={
            <>
              <Repeat aria-hidden />
              <span
                className="min-w-0 truncate"
                data-pa-reply-routine={routine.id ?? ""}
              >
                {routineWords}
              </span>
            </>
          }
        >
          <SheetPart className="break-words text-foreground [&>:first-child]:mt-0">
            {quote}
            {blocks.map((b, j) => (
              <Fragment key={b.key}>{b.draw(j === 0)}</Fragment>
            ))}
          </SheetPart>
        </CardMessage>
      ) : (
        drawPieces({
          blocks,
          head: quote,
          tail: item.tail,
          live: liveTurn,
          said: !conclusion,
        })
      )}
    </MessageRow>
  )
})
