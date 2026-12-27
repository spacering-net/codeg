"use client"

import { useLocale, useTranslations } from "next-intl"

import {
  useHeadlineBalance,
  useWindowLabel,
} from "@/components/usage-limits/usage-limit-card"
import {
  accountWindows,
  sourceStatusText,
  type SourceStatus,
} from "@/lib/source-label"
import {
  figuresOf,
  orderWindows,
  shownPercent,
} from "@/lib/usage-limits/format"
import { cn } from "@/lib/utils"

import { billingOf, type SourceItem } from "./source-view"

const DOT: Record<SourceStatus["type"], string> = {
  ready: "bg-emerald-500",
  used_up: "bg-amber-500",
  no_balance: "bg-amber-500",
  service_down: "bg-amber-500",
  signed_out: "bg-destructive",
  key_refused: "bg-destructive",
  no_key: "bg-destructive",
  no_address: "bg-destructive",
  needs_repair: "bg-destructive",
  off: "bg-muted-foreground/40",
  checking: "animate-pulse bg-muted-foreground/60",
  unknown: "bg-muted-foreground/60",
}

/** How a source stands, as a dot; the line beside it says it in words. */
export function StatusDot({
  status,
  className,
}: {
  status: SourceStatus
  className?: string
}) {
  return (
    <span
      aria-hidden
      data-status={status.type}
      className={cn(
        "inline-block size-2 shrink-0 rounded-full",
        DOT[status.type],
        className
      )}
    />
  )
}

/**
 * A source's second line: what is wrong with it, else what is left of its
 * limits, else its balance and how it charges.
 */
export function useSourceLine(): (item: SourceItem, now: number) => string {
  const t = useTranslations("SourceSettings.line")
  const tStatus = useTranslations("Sources.status")
  const locale = useLocale()
  const windowLabel = useWindowLabel()
  const balanceOf = useHeadlineBalance()
  return ({ source, status, report }, now) => {
    const inWords = sourceStatusText(status, tStatus, locale, now)
    if (status.type !== "ready") return inWords
    const windows = orderWindows(accountWindows(report))
    if (windows.length > 0) {
      return windows
        .map((window) =>
          t("windowLeft", {
            window: windowLabel(window),
            percent: shownPercent(window.used_percent, "left"),
          })
        )
        .join(" · ")
    }
    const figures = report ? figuresOf(report.state) : null
    const money = figures ? balanceOf(figures) : null
    // Money left comes without a word for it, what was spent with one.
    const isLeft = figures?.balances.some(
      ({ id, remaining }) => id.startsWith("balance:") && remaining !== null
    )
    const billing = billingOf(source)
    const parts = [
      billing && t(billing),
      money && (isLeft ? t("balance", { amount: money }) : money),
    ].filter(Boolean)
    return parts.length > 0 ? parts.join(" · ") : inWords
  }
}
