"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { ArrowUpRightIcon } from "lucide-react"

import { Skeleton } from "@/components/ui/skeleton"
import { ShimmerText } from "@/components/ui/shimmer-text"
import type { StepProgress } from "@/lib/activity/progress"
import { cn } from "@/lib/utils"
import { StepBar } from "./step-bar"

/**
 * The line under a sub-agent's title: its steps, what it is
 * doing now — or, once done, the first line of its result — and "Open
 * conversation ↗" when it has a conversation of its own. While it works with
 * nothing at all to show yet, a skeleton holds the line's place, so the line
 * is not late to appear.
 */
export function ProgressLine({
  progress,
  working,
  summary,
  summaryLive,
  onOpenSession,
  actions,
}: {
  progress: StepProgress | null
  /** Still at it: the step bar ends on the step in hand. */
  working: boolean
  summary: string | null
  /** The summary says what it is doing now, not how it ended. */
  summaryLive: boolean
  onOpenSession: (() => void) | null
  /** After it, at the line's end. */
  actions?: ReactNode
}) {
  const t = useTranslations("Folder.chat.delegation")
  const placeholder = working && !progress && !summary && !onOpenSession
  if (!progress && !summary && !onOpenSession && !placeholder) return null
  return (
    <div className="flex min-w-0 items-center gap-3 pb-0.5 text-sm">
      {progress ? <StepBar progress={progress} live={working} /> : null}
      {summary ? (
        // The summary as wide as its words, in the room it fills (on the
        // side its own direction starts): a live summary's light crosses
        // its box. Its direction is the box's: an element with its own `dir`
        // is left out when the box finds its direction from its text.
        <span dir="auto" className="flex min-w-0 flex-1">
          <ShimmerText
            active={summaryLive}
            className={cn(
              "min-w-0 truncate",
              !summaryLive && "text-muted-foreground"
            )}
            title={summary}
          >
            {summary}
          </ShimmerText>
        </span>
      ) : placeholder ? (
        <div
          aria-hidden="true"
          className="flex min-w-0 flex-1 items-center gap-3"
        >
          <Skeleton className="h-1.5 w-10 shrink-0 rounded-4xl bg-foreground/10 motion-reduce:animate-none" />
          <Skeleton className="h-2 w-full max-w-60 rounded-4xl bg-foreground/10 motion-reduce:animate-none" />
        </div>
      ) : (
        <span className="flex-1" />
      )}
      {onOpenSession ? (
        <button
          type="button"
          onClick={onOpenSession}
          className="inline-flex shrink-0 items-center gap-0.5 rounded-sm text-sm text-foreground/80 underline-offset-2 hover:text-foreground hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {t("openDetail")}
          <ArrowUpRightIcon
            aria-hidden="true"
            className="size-3.5 rtl:-scale-x-100"
          />
        </button>
      ) : null}
      {actions}
    </div>
  )
}
