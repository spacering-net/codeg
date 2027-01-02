"use client"

/**
 * One collapsible row for a delegation status / cancel poll. Renders the
 * intent label ("waiting for task <id>'s result" / "canceling task <id>") and
 * an optional check-count hint (`×N`, the number of times the task was
 * polled), with the task's status and execution time at the end of the line
 * (`done · 42s`); expands inline to reveal the result, Markdown-rendered.
 * A task polled more than once paginates through
 * each check's result (latest first) via a `< N / M >` footer whose total
 * matches the `×N` hint.
 *
 * The row takes a pre-resolved `report` + `badge` (the latest poll) plus the
 * per-poll `results` list (one entry per check, `null` where a check returned
 * no text), so a lone check and a task's grouped checks share one row. It is
 * drawn on the activity timeline's rail, whose ring carries the icon and the
 * state.
 */

import { memo, useEffect, useId, useMemo, useState } from "react"
import { ChevronLeft, ChevronRight } from "lucide-react"
import { useTranslations } from "next-intl"

import { cn } from "@/lib/utils"
import type { ResolvedBadge, StatusReport } from "@/lib/delegation-status"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { MessageResponse } from "@/components/ai-elements/message"
import {
  RowChevron,
  RowFigure,
} from "@/components/message/activity/activity-row"
import { ErrorLabel } from "@/components/message/delegation-status-badge"
import { ShimmerText } from "@/components/ui/shimmer-text"
import { useElapsedLabel } from "@/hooks/use-elapsed-label"

interface DelegationStatusRowProps {
  /** Which companion tool this row represents — selects the label + icon. */
  kind: "status" | "cancel"
  taskId: string | null
  report: StatusReport
  badge: ResolvedBadge
  /**
   * One entry per poll of this task, in chronological order (`null` where a
   * poll returned no result text). Its length is the `×N` header hint (when
   * >1) and the expanded panel paginates through the entries (latest shown
   * first), so the badge count and the pager total always equal the check
   * count. Falls back to the single `report.text` so the standalone card is
   * unchanged.
   */
  results?: (string | null)[]
  /** Told whether the row's panel is open, so the rail can run beside it. */
  onOpenChange?: (open: boolean) => void
  /** `child`: a member of a group of checks, in the smaller type of the rows
   *  inside an open group. */
  variant?: "main" | "child"
}

// Memoized: the rows of a card that keeps its polls are the same objects
// across the parent's streaming batches, so they skip those re-renders.
export const DelegationStatusRow = memo(function DelegationStatusRow({
  kind,
  taskId,
  report,
  badge,
  results: resultsProp,
  onOpenChange,
  variant = "main",
}: DelegationStatusRowProps) {
  const t = useTranslations("Folder.chat.delegation")
  const elapsedLabel = useElapsedLabel()
  const panelId = useId()

  const [expanded, setExpanded] = useState(false)

  // The group card passes one entry per poll (so `×N` reflects the actual
  // check count); a standalone card passes nothing and falls back to its
  // single report.
  const results = useMemo<(string | null)[]>(() => {
    if (resultsProp && resultsProp.length > 0) return resultsProp
    return report.text ? [report.text] : []
  }, [resultsProp, report.text])

  // `null` = follow the latest result (the default, matching the collapsed
  // header's latest poll); a number = a page the user explicitly navigated to.
  // Tracking "follow latest" rather than a fixed index matters because the row
  // instance is keyed by task id and survives streaming rerenders — pinning an
  // index at mount would strand a row first seen with one result on page 1/M
  // once more polls arrive. Clamp the explicit case so a shrinking list can
  // never index out of range.
  const [pageIdx, setPageIdx] = useState<number | null>(null)
  const lastIdx = Math.max(results.length - 1, 0)
  const idx =
    pageIdx == null ? lastIdx : Math.min(Math.max(pageIdx, 0), lastIdx)
  const resultText = results[idx]
  const hasResultText = resultText != null && resultText.trim() !== ""
  const hasPager = results.length > 1

  // Expandable as long as at least one poll captured result text; a lone
  // still-running poll with nothing to show stays a plain (non-expandable) row.
  const expandable = results.some((r) => r != null && r.trim() !== "")

  const isRunning = badge.status === "running"
  const duration = elapsedLabel(report.durationMs)
  const open = expandable && expanded
  useEffect(() => {
    onOpenChange?.(open)
  }, [onOpenChange, open])

  const shortId = taskId ? taskId.slice(0, 8) : null
  const label =
    kind === "cancel"
      ? shortId
        ? t("cancelTask", { task: `#${shortId}` })
        : t("cancelTaskNoTask")
      : shortId
        ? t("waitForResult", { task: `#${shortId}` })
        : t("waitForResultNoTask")

  // Laid out like the timeline's other rows: the label with the chevron
  // after it, and the status and time at the end — as a delegation's own row
  // reads `done · 42s`.
  const row = (
    <>
      <span className="flex min-w-0 items-start gap-1">
        <span className="flex min-w-0 items-baseline gap-2">
          <ShimmerText
            active={isRunning}
            className={cn(
              "min-w-0 truncate font-medium",
              !isRunning && "text-activity-secondary"
            )}
            title={taskId ?? undefined}
          >
            {label}
          </ShimmerText>
          {results.length > 1 && (
            <span className="shrink-0 text-xs tabular-nums text-activity-secondary">
              ×{results.length}
            </span>
          )}
        </span>
        {expandable ? <RowChevron open={open} /> : null}
      </span>
      <RowFigure>
        <PollStatusWord
          status={badge.status}
          errorCode={badge.errorCode}
          duration={duration}
        />
      </RowFigure>
    </>
  )
  // The line height goes after the font size (see `ActivityRow`).
  const headerClass = cn(
    "group/row flex w-full min-w-0 items-start py-0.5 text-start",
    variant === "main" ? "text-sm leading-6" : "text-[0.8125rem] leading-6"
  )

  return (
    <>
      {expandable ? (
        <button
          type="button"
          onClick={() => setExpanded((prev) => !prev)}
          aria-expanded={expanded}
          // The panel is only mounted while expanded (keeps the heavy Markdown
          // renderer out of the collapsed tree), so only reference it then —
          // avoids a dangling `aria-controls` target while collapsed.
          aria-controls={expanded ? panelId : undefined}
          className={cn(
            headerClass,
            "activity-row-toggle cursor-pointer rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          )}
        >
          {row}
        </button>
      ) : (
        <div className={headerClass}>{row}</div>
      )}
      {expandable && expanded && (
        <div
          id={panelId}
          className="mt-1 mb-1.5 overflow-hidden rounded-lg border border-border bg-background ws-msg-card"
        >
          {/* Keyed by the page index so switching results remounts the scroll
              area, resetting it to the top (a scrolled long result would
              otherwise leave the next one scrolled mid-way). */}
          {/* One scroll area for the whole result, on the overlay scrollbars;
              its code blocks grow inside it instead of scrolling on their
              own. */}
          <ScrollArea key={idx} className="max-h-80">
            <div className="px-3 pb-2 pt-2">
              {hasResultText ? (
                <div className="prose prose-sm max-w-none break-words text-xs dark:prose-invert [&_ol]:list-inside [&_ul]:list-inside">
                  <MessageResponse>{resultText}</MessageResponse>
                </div>
              ) : (
                <p className="text-xs italic text-muted-foreground">
                  {t("noResultText")}
                </p>
              )}
            </div>
          </ScrollArea>
          {hasPager && (
            <div className="flex items-center justify-center gap-1 border-t border-border px-3 py-1">
              <Button
                type="button"
                variant="ghost"
                size="icon-xs"
                disabled={idx <= 0}
                aria-label={t("prevResult")}
                title={t("prevResult")}
                onClick={() => setPageIdx(idx - 1)}
              >
                <ChevronLeft className="size-3" />
              </Button>
              <span className="min-w-12 text-center text-xs tabular-nums text-muted-foreground">
                {t("resultPageOf", {
                  current: idx + 1,
                  total: results.length,
                })}
              </span>
              <Button
                type="button"
                variant="ghost"
                size="icon-xs"
                disabled={idx >= lastIdx}
                aria-label={t("nextResult")}
                title={t("nextResult")}
                onClick={() => setPageIdx(idx + 1)}
              >
                <ChevronRight className="size-3" />
              </Button>
            </div>
          )}
        </div>
      )}
    </>
  )
})

/** The end of a check's row: `done · 1.2s`; red when it failed. */
function PollStatusWord({
  status,
  errorCode,
  duration,
}: {
  status: ResolvedBadge["status"]
  errorCode?: string
  duration: string | null
}) {
  const t = useTranslations("Folder.chat.delegation.status")
  const time = duration ? ` · ${duration}` : ""
  switch (status) {
    case "err":
      return (
        <span className="text-tone-danger" title={errorCode}>
          <ErrorLabel code={errorCode} />
          {time}
        </span>
      )
    default:
      return (
        <span>
          {t(status)}
          {time}
        </span>
      )
  }
}
