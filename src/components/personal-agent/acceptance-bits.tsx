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
 *  owner's update is still on its way to the work. */
export function HandoffSummary({
  handoff,
  className,
}: {
  handoff: DispatchHandoff | null | undefined
  className?: string
}) {
  const t = useTranslations("PersonalAgent.dispatchCard")
  if (!handoff) return null
  const owner = handoff.owner_excerpt?.trim()
  const notes = handoff.notes?.trim()
  if (!owner && !notes && !handoff.pending) return null
  return (
    <div
      data-pa-handoff
      className={cn(
        "flex flex-col gap-1 text-xs leading-5 text-muted-foreground",
        className
      )}
    >
      {owner ? (
        <div data-pa-owner-words>
          <span className="font-medium text-foreground/80">
            {t("ownerWords")}
          </span>
          <p className="break-words whitespace-pre-line">{owner}</p>
        </div>
      ) : null}
      {notes ? (
        <div data-pa-handoff-notes>
          <span className="font-medium text-foreground/80">{t("notes")}</span>
          <p className="break-words whitespace-pre-line">{notes}</p>
        </div>
      ) : null}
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

/** "Acceptance check · round 2". */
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
      {round != null ? t("checkRound", { round }) : t("check")}
    </p>
  )
}
