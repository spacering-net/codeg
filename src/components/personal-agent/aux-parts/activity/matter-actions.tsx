"use client"

/** The buttons that settle a matter on its row (C1), by whose move it is:
 *
 *  - **needs you** — the owner's: one main button (done, done for this
 *    time, answer) and the rest beside it (put off, hand to the assistant,
 *    not needed);
 *  - **under way** — someone else's: only "not needed" (a message: taken
 *    back, or no longer waited for);
 *  - **coming up** — not yet: done early or skip this time, set a time for
 *    one set aside, not needed.
 *
 *  Each says what it will do before it is pressed (its hint), and what it
 *  did after — a toast with [Undo], the panel's acts taken back within ten
 *  minutes. Handed-out work still moving settles itself. */

import { useId, type ReactElement, type ReactNode } from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  AlarmClock,
  BellOff,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  MessageCircleQuestionMark,
  Send,
  SkipForward,
  X,
} from "lucide-react"
import { toast } from "sonner"
import { create } from "zustand"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import {
  personalAgentItemAct,
  personalAgentItemUndo,
  personalAgentNoticeAct,
} from "@/lib/api"
import { extractAppCommandError } from "@/lib/app-error"
import type {
  ActivityRow,
  DispatchInfo,
  ItemActResult,
  ItemInfo,
} from "@/lib/types"
import { refreshActivity } from "@/stores/personal-agent-activity-store"
import {
  leaveRow,
  returnRow,
  type LeaveToken,
} from "@/stores/personal-agent-activity-leaving-store"
import { markReturn } from "@/stores/personal-agent-return-store"
import { useRoster } from "@/stores/personal-agent-roster-store"
import {
  usePersonalAgentUi,
  type ActivityGroup,
} from "@/stores/personal-agent-ui-store"

import {
  messageText,
  messageWords,
  peerName,
  useMatterError,
  useWhenInSentence,
} from "../../matter-text"
import { useActivityTranslate } from "../../activity-text"
import { repeatText } from "../../due-text"
import { useBotName } from "../../shared"
import { MOVING } from "../use-work"
import { useActSettle, waitForSettle } from "./act-settle"

const SNOOZES = [
  { until: "15m", label: "in15m" },
  { until: "1h", label: "in1h" },
  { until: "tomorrow", label: "tomorrow" },
] as const

type Until = (typeof SNOOZES)[number]["until"]

/** The matters with a call under way, by `bot:item` (how many): one
 *  matter's buttons are drawn apart — what moves it on, what ends it — and
 *  pressing one keeps them all off. */
const useMatterActing = create<{ acting: Record<string, number> }>(() => ({
  acting: {},
}))

function markActing(key: string, on: boolean) {
  useMatterActing.setState((s) => {
    const n = (s.acting[key] ?? 0) + (on ? 1 : -1)
    const acting = { ...s.acting }
    if (n > 0) acting[key] = n
    else delete acting[key]
    return { acting }
  })
}

/** How long a toast with [Undo] stays. */
const UNDO_TOAST_MS = 8_000

/** Whether a matter has a way to settle it on its row: handed-out work
 *  still moving settles itself. */
export function hasItemActions(item: ItemInfo, dispatch: DispatchInfo | null) {
  const state = dispatch?.state ?? item.dispatch_state
  return !(item.kind === "dispatch" && state != null && MOVING.has(state))
}

/** Whether a matter's time is still ahead of now (not fired for it). */
export function timeAhead(item: ItemInfo, now: number): boolean {
  if (!item.due_at) return false
  const due = Date.parse(item.due_at)
  const fired = item.fired_at != null && Date.parse(item.fired_at) >= due - 1000
  return due > now && !fired
}

/** The name of the assistant a row is of. */
export function useRowBotName(): (bot: number | null) => string {
  const entries = useRoster()
  const botName = useBotName()
  return (bot) => {
    if (bot == null) return ""
    const entry = entries?.find((e) => e.id === bot)
    return botName(entry ?? { id: bot, kind: "worker" })
  }
}

/** A matter's title as the owner reads it: a message's, what was written. */
export function matterTitleOf(item: ItemInfo): string {
  return item.kind === "message" ? messageText(item) : item.summary
}

/** Its assistant's conversation, the row shown there. */
function useShowConversation(): (
  bot: number,
  rowId: number | null,
  inDrawer: boolean
) => void {
  const entries = useRoster()
  return (bot, rowId, inDrawer) => {
    const primary = entries?.find((e) => e.id === bot)?.kind === "primary"
    const ui = usePersonalAgentUi.getState()
    // The drawer closes for it: the way back is offered (7.6), to the
    // activity it was in.
    if (inDrawer) markReturn(ui.viewBot)
    ui.setViewBot(primary ? null : bot)
    ui.showConversation()
    if (rowId != null) ui.setPendingJump({ bot, row: rowId })
    if (inDrawer) ui.setAuxOpen(false)
  }
}

/** A refusal because the matter was written since the button read it:
 *  the activity is read again, so the next press acts on it as it is. */
export function refreshIfChanged(e: unknown) {
  const key = extractAppCommandError(e)?.i18n_key
  if (
    key === "matterErrors.changed" ||
    key === "matterErrors.reminderAnswered"
  ) {
    refreshActivity()
  }
}

/** The undo tokens being taken back: an [Undo] pressed again — on the row,
 *  or on the toast that carries the same token — while one is under way
 *  does nothing. */
const undoing = new Set<number>()

/** Take back an act from the panel (`undo`, its token): what the owner is
 *  told either way, and the matter as the undo left it (`null`: not taken
 *  back). */
export function useUndoMatter(): (
  bot: number | null,
  itemId: number,
  undo: number,
  /** What to say once it is taken back (a generic "Undone" else). */
  said?: string
) => Promise<ItemInfo | null> {
  const t = useTranslations("PersonalAgent.matter.toast")
  const errorText = useMatterError()
  return (bot, itemId, undo, said) => {
    if (undoing.has(undo)) return Promise.resolve(null)
    undoing.add(undo)
    return personalAgentItemUndo(bot, itemId, undo)
      .then((item) => {
        toast.success(said ?? t("undone"))
        refreshActivity()
        return item
      })
      .catch((e) => {
        undoing.delete(undo)
        refreshIfChanged(e)
        toast.error(errorText(e))
        return null
      })
  }
}

type Act =
  | { op: "done"; how: "done" | "doneThis" | "doneEarly" }
  | { op: "skip" }
  | { op: "done"; how: "merged" | "ack" }
  | { op: "drop"; how: "drop" | "stop" }
  | { op: "snooze"; until: Until }

/** Each of a matter's buttons. */
type MatterLineKey =
  | "merged"
  | "ack"
  | "drop"
  | "stop"
  | "answer"
  | "answerMain"
  | "skip"
  | "doneEarly"
  | "done"
  | "setTime"
  | "snooze"
  | "handOver"

/** A matter's buttons, in order, and whether each lets it go (`end`: in a
 *  "More", apart from what moves it on) — what `MatterActions` draws. */
export function matterLines(
  row: ActivityRow,
  item: ItemInfo,
  group: ActivityGroup,
  dispatch: DispatchInfo | null,
  mode: "v2" | "legacy",
  now: number
): { key: MatterLineKey; end: boolean }[] {
  if (!hasItemActions(item, dispatch)) return []
  const act = (key: MatterLineKey) => ({ key, end: false })
  const drop = (key: "drop" | "stop") => ({ key, end: true })
  // A matter its assistant or something outside is on takes no time from
  // here: codeg refuses one (it would keep its own).
  const timed = item.waits_for !== "agent" && item.waits_for !== "external"
  const time = (key: "setTime" | "snooze") => (timed ? [act(key)] : [])
  const repeating = item.repeat != null
  // Handed-out work no longer moving: closed by the owner — a pull
  // request as merged, anything else as seen.
  if (item.kind === "dispatch") {
    const state = dispatch?.state ?? item.dispatch_state
    const merged = state === "completed" && item.waits_for === "external"
    if (mode === "v2") {
      // Failed: given up on, on purpose — nothing to "acknowledge".
      if (state === "failed" || state === "interrupted") return [drop("drop")]
      // A pull request delivered and watched is its watch's: codeg
      // closes the matter as it is merged. One no longer watched is the
      // owner's to close, as before.
      if (row.pr != null) return []
    }
    return [act(merged ? "merged" : "ack"), drop("drop")]
  }

  if (item.kind === "when_mentioned") return [drop("stop")]

  // Someone else's move: only letting it go.
  if (
    group === "watching" ||
    group === "running" ||
    group === "watch" ||
    item.kind === "message"
  )
    return [drop("drop")]

  if (group === "next") {
    if (item.kind === "question") return [act("answer"), drop("drop")]
    if (repeating && item.due_at) return [act("skip"), drop("stop")]
    if (timeAhead(item, now)) return [act("doneEarly"), drop("drop")]
    return [...time("setTime"), drop("drop")]
  }

  // Needs you.
  if (item.kind === "question")
    return [act("answerMain"), ...time("snooze"), drop("drop")]
  return [
    act("done"),
    ...time("snooze"),
    ...(row.card_notice_id != null && row.bot_id != null
      ? [act("handOver")]
      : []),
    drop(repeating ? "stop" : "drop"),
  ]
}

/** Which of a matter's buttons to draw: what moves it on (`acts`, on its
 *  card's row), what lets it go (`ends`, in a "More" — red when that ends
 *  it), or all of them in a row. */
export type MatterPart = "acts" | "ends" | "all"

export function MatterActions({
  row,
  item,
  group,
  dispatch,
  now,
  inDrawer,
  mode = "legacy",
  list,
  part = "all",
}: {
  row: ActivityRow
  item: ItemInfo
  group: ActivityGroup
  dispatch: DispatchInfo | null
  now: number
  inDrawer: boolean
  /** The five groups (`v2`): every button says what it does (5.5); an
   *  older codeg's four (`legacy`): as they were. */
  mode?: "v2" | "legacy"
  /** Whose list it is drawn in (`listOf`): what it leaves once acted on
   *  (7.4). None: it does not leave. */
  list?: string
  /** Its buttons that move it on, those that end it, or all; in a "More"
   *  (`ends`), a time's menu opens beside its line. */
  part?: MatterPart
}) {
  const t = useTranslations("PersonalAgent.matter")
  const tr = useTranslations("PersonalAgent.reminder")
  const tw = useActivityTranslate()
  const locale = useLocale()
  const errorText = useMatterError()
  const when = useWhenInSentence()
  const undoMatter = useUndoMatter()
  const showConversation = useShowConversation()
  const name = useRowBotName()(row.bot_id)
  const bot = row.bot_id
  // Pressed, every button of the matter is off until its call returns —
  // on its card's row and in its "More" alike.
  const actingKey = `${bot ?? "primary"}:${item.id}`
  const acting = useMatterActing((s) => (s.acting[actingKey] ?? 0) > 0)
  const setActing = (on: boolean) => markActing(actingKey, on)
  // Done, the buttons stay off until the row as read shows it.
  const settleKey = `item:${item.id}`
  const settle = useActSettle(settleKey, item.updated_at)
  const busy = acting || settle.waiting
  const hintId = useId()
  // Its red part is drawn in a "More": a time's menu opens beside its line.
  const inMenu = part === "ends"
  if (!hasItemActions(item, dispatch)) return null

  const title = matterTitleOf(item)
  const peer = peerName(item)
  const repeating = item.repeat != null
  const ahead = timeAhead(item, now)
  const acts = item.at_due === "act"

  // What the act did, in the owner's words, with [Undo] when it can be.
  const tell = (
    act: Act,
    res: ItemActResult | undefined,
    /** This act's leaving (7.4): what its [Undo] brings back. */
    leaving: LeaveToken | null
  ) => {
    const left = res?.item ?? item
    const ended = left.status === "done" || left.status === "dropped"
    const next = left.due_at ? when(left.due_at) : ""
    let text: string
    if (act.op === "snooze") {
      text = left.due_at
        ? acts
          ? t("toast.snoozeAct", { name, when: next })
          : t("toast.snoozeNotify", { when: next })
        : t("toast.dropped", { title })
    } else if (act.op === "drop") {
      if (item.kind === "message" && res?.withdrawn === true)
        text = t("toast.withdrawn", { peer })
      else if (item.kind === "message")
        text = t("toast.notWithdrawn", { name, peer })
      else if (act.how === "stop") text = t("toast.stopped", { title })
      else text = t("toast.dropped", { title })
    } else if (act.op === "skip") {
      text = ended ? t("toast.skipEnded") : t("toast.skipNext", { when: next })
    } else if (act.how === "doneThis") {
      text = ended ? t("toast.doneEnded") : t("toast.doneNext", { when: next })
    } else {
      text = t("toast.done", { title })
    }
    const undo = res?.undo
    const notRefreshed = t("toast.notRefreshed")
    toast.success(text, {
      duration: UNDO_TOAST_MS,
      action:
        undo != null
          ? {
              label: t("act.undo"),
              // The row may be drawn elsewhere by now (another group): it
              // waits by its key, wherever it is.
              onClick: () => {
                // Back where it was, as the undo leaves it.
                if (leaving != null) returnRow(leaving)
                void undoMatter(
                  bot,
                  item.id,
                  undo,
                  act.op === "skip" ? t("toast.undoneSkip") : undefined
                ).then((back) => {
                  if (back) {
                    waitForSettle(
                      settleKey,
                      { atLeast: back.updated_at },
                      notRefreshed
                    )
                  }
                })
              },
            }
          : undefined,
    })
  }

  // Every act carries the version the button read: one the row's read went
  // past (a stale button) is refused, never done to the matter as it is
  // now — a repeating one's next time skipped too.
  const run = (act: Act) => {
    setActing(true)
    // It leaves its group at once (7.4); back if the act fails.
    const left =
      mode === "v2" && list != null ? leaveRow(row.key, group, list) : null
    const call =
      act.op === "snooze"
        ? personalAgentItemAct(
            bot,
            item.id,
            "snooze",
            act.until,
            "panel",
            item.updated_at
          )
        : personalAgentItemAct(
            bot,
            item.id,
            act.op,
            undefined,
            "panel",
            item.updated_at
          )
    call
      .then((res) => {
        const wrote = res?.item?.updated_at
        if (wrote) settle.waitFor({ atLeast: wrote })
        refreshActivity()
        tell(act, res, left)
      })
      .catch((e) => {
        if (left != null) returnRow(left)
        refreshIfChanged(e)
        toast.error(errorText(e))
      })
      .finally(() => setActing(false))
  }

  // [Hand to …]: the owner's message quoting the open reminder card.
  const handOver = () => {
    const notice = row.card_notice_id
    if (notice == null) return
    setActing(true)
    const left =
      mode === "v2" && list != null ? leaveRow(row.key, group, list) : null
    const seen = item.updated_at
    personalAgentNoticeAct(
      notice,
      "hand_over",
      bot,
      tr("handOverText", { summary: title }),
      seen
    )
      .then(() => {
        // Handed over writes the matter: off until the row is read past
        // the version this press saw (or it moves to "under way").
        settle.waitFor({ differs: seen })
        toast.success(t("toast.handed", { name }))
        refreshActivity()
      })
      .catch((e) => {
        if (left != null) returnRow(left)
        refreshIfChanged(e)
        toast.error(errorText(e))
      })
      .finally(() => setActing(false))
  }

  // [Answer]: its assistant's conversation, at the reply that asked, the
  // box set to answer it.
  const answer = () => {
    if (bot == null) return
    usePersonalAgentUi
      .getState()
      .setPendingAnswer({ bot, itemId: item.id, summary: item.summary })
    showConversation(bot, item.origin_timeline_id, inDrawer)
  }

  // What a button will do, before it is pressed: a tooltip on pointer and
  // focus, and its description for a screen reader (always there, not only
  // while the tooltip shows).
  const hinted = (key: string, hint: string | null, trigger: ReactElement) =>
    hint ? (
      <TooltipProvider key={key} delayDuration={300}>
        <Tooltip>
          <TooltipTrigger asChild>{trigger}</TooltipTrigger>
          <TooltipContent>{hint}</TooltipContent>
        </Tooltip>
        <span id={`${hintId}-${key}`} className="sr-only">
          {hint}
        </span>
      </TooltipProvider>
    ) : (
      trigger
    )

  const button = (
    key: string,
    label: string,
    hint: string | null,
    onClick: () => void,
    opts: {
      main?: boolean
      icon?: ReactNode
      quiet?: boolean
      /** It ends the matter: in a "More"'s red part. */
      danger?: boolean
    } = {}
  ) =>
    hinted(
      key,
      hint,
      <Button
        key={key}
        size="xs"
        variant={opts.main ? "default" : opts.quiet ? "ghost" : "outline"}
        className={opts.quiet ? "text-muted-foreground" : undefined}
        disabled={busy}
        onClick={onClick}
        aria-describedby={hint ? `${hintId}-${key}` : undefined}
        data-pa-item-act={key}
        data-pa-danger={opts.danger ? "" : undefined}
      >
        {opts.icon}
        {label}
      </Button>
    )

  // A matter its assistant or something outside is on takes no time from
  // here: codeg refuses one (it would keep its own).
  const timed = item.waits_for !== "agent" && item.waits_for !== "external"
  const timeMenu = (key: "snooze" | "setTime") => {
    if (!timed) return null
    const hint =
      key === "snooze"
        ? acts
          ? t("hint.snoozeAct", { name })
          : t("hint.snoozeNotify")
        : acts
          ? t("hint.setTimeAct", { name })
          : t("hint.setTimeNotify")
    return (
      <DropdownMenu key={key}>
        <TooltipProvider delayDuration={300}>
          <Tooltip>
            <TooltipTrigger asChild>
              <DropdownMenuTrigger asChild>
                <Button
                  size="xs"
                  variant="outline"
                  disabled={busy}
                  aria-describedby={`${hintId}-${key}`}
                  data-pa-item-act={`${key}-menu`}
                >
                  {inMenu ? <AlarmClock aria-hidden /> : <Clock aria-hidden />}
                  {t(`act.${key}`)}
                  {inMenu ? (
                    <ChevronRight
                      aria-hidden
                      className="ms-auto opacity-60 rtl:-scale-x-100"
                    />
                  ) : (
                    <ChevronDown aria-hidden className="-ms-0.5 opacity-60" />
                  )}
                </Button>
              </DropdownMenuTrigger>
            </TooltipTrigger>
            <TooltipContent>{hint}</TooltipContent>
          </Tooltip>
        </TooltipProvider>
        <span id={`${hintId}-${key}`} className="sr-only">
          {hint}
        </span>
        <DropdownMenuContent
          align="start"
          side={inMenu ? "right" : "bottom"}
          sideOffset={inMenu ? 8 : 4}
        >
          {SNOOZES.map((c) => (
            <DropdownMenuItem
              key={c.until}
              onSelect={() => run({ op: "snooze", until: c.until })}
              data-pa-item-act={`snooze-${c.until}`}
            >
              <Clock aria-hidden />
              {t(`act.${c.label}`)}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    )
  }

  // How a repeating one goes on after this time: by its rule.
  const rule = item.repeat ? repeatText(tw, item.repeat, now, locale) : ""
  const nextHint = (doneKey: "doneNext" | "skipNext") =>
    rule ? t(`hint.${doneKey}`, { rule }) : null

  // What letting it go does, in its words (5.5) — never "not needed".
  const dropWords = (how: "drop" | "stop"): string => {
    if (mode !== "v2" || how === "stop") return t(`act.${how}`)
    if (item.kind === "message") {
      if (messageWords(item)?.toMe) return t("act.noReplyNeeded")
      return row.why?.kind === "queued"
        ? t("act.withdrawMessage")
        : t("act.stopWaiting")
    }
    if (item.kind === "question") return t("act.noAnswerNeeded")
    if (item.kind === "dispatch") return t("act.giveUp")
    if (ahead) return acts ? t("act.noNeedToDo") : t("act.cancelReminder")
    if (item.kind === "followup" || item.waits_for === "agent")
      return t("act.stopFollowing")
    if (item.waits_for === "time" && !item.due_at) return t("act.remove")
    if (item.due_at) return t("act.wontDo")
    return t("act.drop")
  }

  // Letting it go ends it — but for an answer or a reply the owner says
  // is not needed, which settles it as the owner's to answer.
  const endsIt = (how: "drop" | "stop"): boolean =>
    how === "stop" ||
    !(
      item.kind === "question" ||
      (item.kind === "message" && messageWords(item)?.toMe === true)
    )

  const dropButton = (how: "drop" | "stop") => {
    const hint =
      how === "stop"
        ? t("hint.stop")
        : item.kind === "message"
          ? t("hint.dropMessage", { name, peer })
          : item.kind === "question"
            ? t("hint.dropQuestion", { name })
            : t("hint.drop", { name })
    return button(how, dropWords(how), hint, () => run({ op: "drop", how }), {
      quiet: true,
      danger: endsIt(how),
      icon: how === "stop" ? <BellOff aria-hidden /> : <X aria-hidden />,
    })
  }

  const handOverButton =
    row.card_notice_id != null && bot != null
      ? button(
          "hand-over",
          t("act.handOver", { name }),
          t("hint.handOver", { name }),
          handOver,
          {
            icon: <Send aria-hidden />,
          }
        )
      : null

  const answerButton = (main: boolean) =>
    button("answer", t("act.answer"), t("hint.answer", { name }), answer, {
      main,
      icon: <MessageCircleQuestionMark aria-hidden />,
    })

  const node = (key: MatterLineKey): ReactNode => {
    switch (key) {
      case "merged":
      case "ack":
        return button(
          key,
          t(key === "merged" ? "act.merged" : "act.ack"),
          key === "merged" ? t("hint.merged", { name }) : t("hint.ack"),
          () => run({ op: "done", how: key }),
          { icon: <Check aria-hidden /> }
        )
      case "drop":
      case "stop":
        return dropButton(key)
      case "answer":
      case "answerMain":
        return answerButton(key === "answerMain")
      case "skip":
        return button(
          "skip",
          t("act.skipThis"),
          nextHint("skipNext"),
          () => run({ op: "skip" }),
          { icon: <SkipForward aria-hidden /> }
        )
      case "doneEarly":
        return button(
          "done",
          t("act.doneEarly"),
          null,
          () => run({ op: "done", how: "doneEarly" }),
          { icon: <Check aria-hidden /> }
        )
      case "done":
        return button(
          "done",
          t(repeating ? "act.doneThis" : "act.done"),
          repeating ? nextHint("doneNext") : null,
          () => run({ op: "done", how: repeating ? "doneThis" : "done" }),
          { main: true, icon: <Check aria-hidden /> }
        )
      case "setTime":
      case "snooze":
        return timeMenu(key)
      case "handOver":
        return handOverButton
    }
  }
  const lines = matterLines(row, item, group, dispatch, mode, now)
    .map((l) => ({ node: node(l.key), end: l.end }))
    .filter((l) => l.node != null)
  const shown =
    part === "all" ? lines : lines.filter((l) => l.end === (part === "ends"))
  if (shown.length === 0) return null
  return <>{shown.map((l) => l.node)}</>
}
