"use client"

/**
 * A routine in the activity's "routines and reminders" (C4, 6.9), on an
 * activity card as every other thing there: its icon, what it is called,
 * when it runs; its state panel — running, paused (why, when codeg paused
 * it), or when it runs next — and how its last run went among its facts;
 * its details, its latest runs and what it does; its "More" — [Edit]
 * [Run now] [Pause/Resume] [Delete].
 */

import { useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  CalendarClock,
  Check,
  CirclePause,
  CirclePlay,
  History,
  Pause,
  Play,
  Repeat,
  Trash2,
  X,
} from "lucide-react"
import { toast } from "sonner"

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
import { Button } from "@/components/ui/button"
import { usePersonalAgent } from "@/contexts/personal-agent-context"
import { personalAgentRoutineAct } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type {
  Routine,
  RoutineAction,
  RoutineRun,
  RoutineRunOutcome,
} from "@/lib/types"
import { cn } from "@/lib/utils"
import { refreshActivity } from "@/stores/personal-agent-activity-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import {
  eventWords,
  OutcomeWord,
  precheckWords,
  RoutineWhen,
  useWhen,
} from "./routine-bits"
import {
  ActivityCard,
  DetailSection,
  FactLine,
  type CardState,
} from "./aux-parts/activity/activity-card"
import {
  type RowMenuHandle,
  type RowMenuProps,
} from "./aux-parts/activity/row-menu"

/** A last run that says something is wrong: its line in the caution's
 *  colour. */
const WRONG_OUTCOMES = new Set(["failed", "missed", "asked", "declined"])

/** Where the last run's words go in "Last run: {outcome}". */
const OUTCOME_SLOT = "\u0001"

/** A run among its latest, as a square: done well green, gone wrong red,
 *  waiting on the owner amber, running sky, the rest quiet. */
const RUN_SQUARE: Record<RoutineRunOutcome, string> = {
  reported: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
  silent: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
  skipped: "bg-muted text-muted-foreground",
  failed: "bg-red-500/15 text-red-700 dark:text-red-300",
  missed: "bg-red-500/15 text-red-700 dark:text-red-300",
  declined: "bg-muted text-muted-foreground",
  asked: "bg-amber-500/15 text-amber-700 dark:text-amber-300",
  running: "bg-sky-500/15 text-sky-700 dark:text-sky-300",
  stopped: "bg-muted text-muted-foreground",
}

/** Its latest runs, oldest first: a square each, how it went on hover. */
function RunSquares({ runs }: { runs: RoutineRun[] }) {
  const t = useTranslations("PersonalAgent.routines")
  const when = useWhen()
  return (
    <div className="flex flex-wrap items-center gap-1" data-pa-routine-runs>
      {[...runs].reverse().map((run) => {
        const words = `${when(run.ended_at ?? run.started_at)} · ${t(
          `outcome.${run.outcome}` as "outcome.failed"
        )}`
        const good = run.outcome === "reported" || run.outcome === "silent"
        const bad = WRONG_OUTCOMES.has(run.outcome)
        return (
          <span
            key={run.id}
            role="img"
            aria-label={words}
            title={words}
            data-pa-routine-run={run.outcome}
            className={cn(
              "inline-flex size-[1.125rem] items-center justify-center rounded-[calc(var(--radius)*0.5)]",
              RUN_SQUARE[run.outcome]
            )}
          >
            {good ? (
              <Check aria-hidden className="size-2.5" strokeWidth={3} />
            ) : bad ? (
              <X aria-hidden className="size-2.5" strokeWidth={3} />
            ) : (
              <span aria-hidden className="size-1 rounded-full bg-current" />
            )}
          </span>
        )
      })}
    </div>
  )
}

export function RoutineRow({
  r,
  readOnly,
  flash = false,
}: {
  r: Routine
  readOnly: boolean
  /** Just brought into view: marked for a moment. */
  flash?: boolean
}) {
  const t = useTranslations("PersonalAgent.routines")
  const ta = useTranslations("PersonalAgent.feed")
  const { botId } = usePersonalAgent()
  const openEditor = usePersonalAgentUi((s) => s.openRoutineEditor)
  const thing = `routine:${r.id}`
  const open = usePersonalAgentUi((s) => s.activityOpen[thing] ?? false)
  const setOpen = usePersonalAgentUi((s) => s.setActivityOpen)
  const when = useWhen()
  const [busy, setBusy] = useState<RoutineAction | null>(null)
  // Its "More": from its button, or a right click on the card.
  const menuRef = useRef<RowMenuHandle>(null)
  const [deleting, setDeleting] = useState(false)
  const act = async (a: RoutineAction) => {
    if (busy) return
    setBusy(a)
    try {
      await personalAgentRoutineAct(botId, r.id, a)
      refreshActivity()
    } catch (e) {
      toast.error(toErrorMessage(e))
    } finally {
      setBusy(null)
    }
  }
  // Running: not one waiting on the owner to confirm, which has not ended
  // either and says so on its last run's line.
  const running = r.last[0]?.outcome === "running"
  // Its last run that ended (or waits on the owner): the one running is
  // its state.
  const last = r.last.find((x) => x.outcome !== "running")
  // Paused by codeg: why, in the caution's colour — and its panel so.
  const codegPaused =
    !r.enabled &&
    (r.paused_reason === "failures" ||
      r.paused_reason === "work_agent" ||
      r.paused_reason === "upgrade")
  const edit = () =>
    openEditor({ botId, routineId: r.id, draft: null, noticeId: null })
  // When it runs — and what it waits for first, if anything — after what
  // it is.
  const precheck = precheckWords(t, r.precheck)
  const whenText =
    r.cron || r.event ? (
      <>
        {r.cron ? (
          <RoutineWhen cron={r.cron} event={null} zone={r.timezone} />
        ) : (
          eventWords(t, r.event!)
        )}
        {precheck ? (
          <span data-pa-routine-precheck>{` · ${precheck}`}</span>
        ) : null}
      </>
    ) : precheck ? (
      <span data-pa-routine-precheck>{precheck}</span>
    ) : null
  // Where it stands: running, paused, or its next run.
  // Its run under way, said after its pause when it is paused meanwhile.
  const runningWord = (
    <span data-pa-routine-status="running">{ta("routineRunning")}</span>
  )
  // Where it stands: paused (why, when codeg paused it — a run still under
  // way said after it), running, or its next run.
  // Its word coloured by whether it runs: on or running green, paused red
  // (its box grey, codeg's pause amber).
  const on = { tone: "green", icon: CirclePlay } as const
  const state: CardState = !r.enabled
    ? {
        tone: codegPaused ? "amber" : "muted",
        mark: { tone: "red", icon: CirclePause },
        live: running,
        word: <span data-pa-routine-state>{t("paused.owner")}</span>,
        what: running ? runningWord : undefined,
        say: codegPaused
          ? {
              text: (
                <span data-pa-routine-wrong>
                  {r.paused_reason === "work_agent"
                    ? t("card.pausedWorkAgent")
                    : r.paused_reason === "upgrade"
                      ? t("card.pausedUpgrade")
                      : t("card.pausedFailures")}
                </span>
              ),
            }
          : null,
      }
    : running
      ? {
          tone: "sky",
          mark: { tone: "green" },
          live: true,
          word: runningWord,
        }
      : r.trigger === "schedule" && r.next_run_at
        ? {
            tone: "muted",
            mark: on,
            word: t("row.next"),
            time: (
              <span data-pa-routine-status="next">{when(r.next_run_at)}</span>
            ),
            at: r.next_run_at,
          }
        : { tone: "muted", mark: on, word: ta("routineOn") }
  // Its last run: "Last run: " and what follows it, in its words' order —
  // among its facts, its icon in the panel's icon column.
  const [lastHead, lastTail = ""] = ta("routineLast", {
    outcome: OUTCOME_SLOT,
  }).split(OUTCOME_SLOT)
  const lastWrong = last != null && WRONG_OUTCOMES.has(last.outcome)
  const facts = last ? (
    <FactLine icon={History}>
      {/* Each fact kept whole on the line: it wraps between them. */}
      <p
        className={cn(
          "min-w-0 break-words",
          lastWrong && "text-amber-700 dark:text-amber-300"
        )}
        data-pa-routine-last={last.outcome}
      >
        {lastHead}
        <span className="whitespace-nowrap tabular-nums">
          {when(last.ended_at ?? last.started_at)}
        </span>
        {" · "}
        {lastWrong ? (
          // The line's caution colour, all of it.
          <span
            className="whitespace-nowrap"
            data-pa-routine-outcome={last.outcome}
          >
            {t(`outcome.${last.outcome}` as "outcome.failed")}
          </span>
        ) : (
          <OutcomeWord outcome={last.outcome} />
        )}
        {" · "}
        <span className="whitespace-nowrap tabular-nums">
          {t("row.runs", { n: r.runs })}
        </span>
        {last.note && last.outcome !== "reported" ? (
          <span className={cn(!lastWrong && "text-muted-foreground")}>
            {" · "}
            {last.note}
          </span>
        ) : null}
        {lastTail}
      </p>
    </FactLine>
  ) : null
  // Its details: its latest runs, what it does.
  const what = r.what.trim()
  const sections = [
    r.last.length > 0 ? (
      <DetailSection
        key="runs"
        label={ta("routineRecent", { count: r.last.length })}
      >
        <RunSquares runs={r.last} />
      </DetailSection>
    ) : null,
    what ? (
      <DetailSection key="what" label={ta("routineWhat")}>
        <p className="line-clamp-6 break-words whitespace-pre-line text-foreground/85">
          {what}
        </p>
      </DetailSection>
    ) : null,
  ].filter((x) => x != null)
  // What moves it on, on its card's row: run it, pause or resume it.
  const acts = readOnly ? null : (
    <>
      {r.enabled ? (
        <Button
          size="xs"
          variant="outline"
          disabled={busy != null}
          onClick={() => void act("run_now")}
          data-pa-routine-act="run_now"
        >
          <Play aria-hidden />
          {ta("act.runNow")}
        </Button>
      ) : null}
      <Button
        size="xs"
        variant="outline"
        disabled={busy != null}
        onClick={() => void act(r.enabled ? "pause" : "resume")}
        data-pa-routine-act={r.enabled ? "pause" : "resume"}
      >
        {r.enabled ? <Pause aria-hidden /> : <CirclePlay aria-hidden />}
        {r.enabled ? ta("act.pauseRoutine") : ta("act.resumeRoutine")}
      </Button>
    </>
  )
  // The rest, in its "More": edit it, delete it.
  // Read only: its details' line alone, when it has details.
  const menu: Omit<RowMenuProps, "details"> | null = readOnly
    ? sections.length > 0
      ? { ref: menuRef, label: t("more") }
      : null
    : {
        ref: menuRef,
        open: edit,
        openWhat: "routine",
        disabled: busy != null,
        label: t("more"),
        ends: (
          <Button
            size="xs"
            variant="ghost"
            onClick={() => setDeleting(true)}
            data-pa-routine-act="delete"
            data-pa-danger
          >
            <Trash2 aria-hidden />
            {ta("act.deleteRoutine")}
          </Button>
        ),
      }
  return (
    <>
      <ActivityCard
        title={r.title}
        tags={[
          { key: "kind", icon: Repeat, label: ta("routineKind") },
          ...(whenText
            ? [
                {
                  key: "when",
                  icon: CalendarClock,
                  label: whenText,
                  data: { "data-pa-routine-line": "" },
                },
              ]
            : []),
        ]}
        state={{ ...state, facts }}
        details={
          sections.length > 0
            ? {
                open,
                onToggle: () => setOpen(thing, !open),
                label: ta("detailsWhat.runs"),
                body: sections,
              }
            : null
        }
        acts={acts}
        quietActs
        menu={menu}
        flash={flash}
        className="scroll-mt-12"
        data-pa-routine={r.id}
        data-pa-routine-enabled={r.enabled ? "on" : "off"}
        data-pa-activity-row={`routine:${r.id}`}
        onContextMenu={
          menu
            ? (e) => {
                // Not while an act on it is under way: its button is off.
                if (e.defaultPrevented || busy != null) return
                const at = e.target as Element
                if (at.closest("a[href], input, textarea")) return
                const picked = window.getSelection()
                if (picked && !picked.isCollapsed && picked.toString().trim())
                  return
                e.preventDefault()
                menuRef.current?.openAt(e.clientX, e.clientY)
              }
            : undefined
        }
      />
      <AlertDialog open={deleting} onOpenChange={setDeleting}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("deleteTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("deleteDescription", { title: r.title })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => void act("delete")}
              data-pa-routine-delete-confirm
            >
              {t("delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
