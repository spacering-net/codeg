"use client"

/**
 * The small pieces of acceptance (7.5) other cards show:
 * - `VerdictChip`: what a check found, on its tone;
 * - `HandoffSummary`: what the work was handed — the owner's words, the
 *   assistant's notes;
 * - `CheckLabel`: the line that says a piece of work is the acceptance check
 *   of another — which round.
 */

import { useTranslations } from "next-intl"
import { ChevronDown, ChevronUp } from "lucide-react"

import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import type { CheckVerdict, DispatchHandoff } from "@/lib/types"
import { cn } from "@/lib/utils"

const VERDICTS: readonly CheckVerdict[] = ["pass", "fail", "unverified"]

export function asVerdict(v: unknown): CheckVerdict | null {
  return typeof v === "string" && VERDICTS.includes(v as CheckVerdict)
    ? (v as CheckVerdict)
    : null
}

/** A verdict as a tone: passed green, failed red, unverified amber. */
export function verdictTone(v: CheckVerdict | null): string {
  switch (v) {
    case "pass":
      return "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
    case "fail":
      return "bg-red-500/15 text-red-700 dark:text-red-300"
    default:
      return "bg-amber-500/15 text-amber-700 dark:text-amber-300"
  }
}

export function VerdictChip({ verdict }: { verdict: CheckVerdict | null }) {
  const t = useTranslations("PersonalAgent.acceptance.verdict")
  return (
    <span
      data-pa-verdict={verdict ?? "unverified"}
      className={cn(
        "inline-flex h-5 shrink-0 items-center rounded-full px-2 text-[0.6875rem] font-medium whitespace-nowrap",
        verdictTone(verdict)
      )}
    >
      {t(verdict ?? "unverified")}
    </span>
  )
}

/** What a dispatch was handed, as its card shows it: the owner's own
 *  words (the first of them, cut), the assistant's notes, and whether the
 *  owner's update is still on its way to the work — each under its label
 *  in a column of its own, cut at a few lines until asked for all. */
export function HandoffSummary({
  handoff,
  className,
}: {
  handoff: DispatchHandoff | null | undefined
  className?: string
}) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  const owner = handoff?.owner_excerpt?.trim() ?? ""
  const notes = handoff?.notes?.trim() ?? ""
  if (!handoff || (!owner && !notes && !handoff.pending)) return null
  return (
    <div
      data-pa-handoff
      className={cn("flex min-w-0 flex-col gap-1.5 text-xs", className)}
    >
      {owner || notes ? <HandoffWords owner={owner} notes={notes} /> : null}
      {handoff.pending ? (
        <p className="flex">
          <span
            data-pa-handoff-pending
            className="inline-flex h-5 items-center rounded-full bg-amber-500/15 px-2 font-medium text-amber-700 dark:text-amber-300"
          >
            {t("handoffPending")}
          </span>
        </p>
      ) : null}
    </div>
  )
}

/** The owner's words and the notes, a label before each, cut at a few
 *  lines with the way to the rest under them — under the words, not the
 *  labels. */
function HandoffWords({ owner, notes }: { owner: string; notes: string }) {
  const t = useTranslations("PersonalAgent")
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDListElement>(`${owner}\u0000${notes}`)
  const clipped = !expanded
  return (
    <div className="grid min-w-0 grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1">
      <dl
        ref={contentRef}
        id={contentId}
        className={cn(
          "col-span-2 grid min-w-0 grid-cols-subgrid gap-y-1 leading-5",
          clipped && "max-h-[6.25rem] overflow-hidden",
          clipped && isOverflowing && "collapsed-content-fade"
        )}
      >
        {owner ? (
          <>
            <dt className="text-muted-foreground">
              {t("dispatchCard.ownerWords")}
            </dt>
            <dd
              data-pa-owner-words
              className="break-words whitespace-pre-line text-foreground/85"
            >
              {owner}
            </dd>
          </>
        ) : null}
        {notes ? (
          <>
            <dt className="text-muted-foreground">{t("dispatchCard.notes")}</dt>
            <dd
              data-pa-handoff-notes
              className="break-words whitespace-pre-line text-foreground/85"
            >
              {notes}
            </dd>
          </>
        ) : null}
      </dl>
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          className="col-start-2 inline-flex items-center gap-0.5 justify-self-start rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          {expanded ? t("event.less") : t("event.more")}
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

/** A handoff as a card's data keeps it. */
export function asHandoff(v: unknown): DispatchHandoff | null {
  if (!v || typeof v !== "object") return null
  const h = v as Record<string, unknown>
  if (typeof h.version !== "number") return null
  return {
    version: h.version,
    delivered_version:
      typeof h.delivered_version === "number" ? h.delivered_version : null,
    owner_excerpt: typeof h.owner_excerpt === "string" ? h.owner_excerpt : null,
    task_excerpt: typeof h.task_excerpt === "string" ? h.task_excerpt : null,
    notes: typeof h.notes === "string" ? h.notes : null,
    sources: Array.isArray(h.sources)
      ? h.sources.filter((x): x is string => typeof x === "string")
      : [],
    pending: h.pending === true,
  }
}

/** "Acceptance check · round 2" — the first round, the only one most
 *  work has, just "Acceptance check". */
export function CheckLabel({
  round,
  className,
}: {
  round: number | null
  className?: string
}) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  return (
    <p
      data-pa-check-label={round ?? ""}
      className={cn("text-xs text-muted-foreground", className)}
    >
      {round != null && round > 1 ? t("checkRound", { round }) : t("check")}
    </p>
  )
}
