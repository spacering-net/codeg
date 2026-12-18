"use client"

/**
 * Its context: how full it is, against the threshold where codeg
 * compacts it — and, under the meter, the same figures a conversation's
 * composer shows (the window's occupancy and what the session spent),
 * with the way to tidy it now, or to move where it happens, right here.
 */

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Percent, Play, Shrink } from "lucide-react"
import { toast } from "sonner"
import { Button } from "@/components/ui/button"
import { Progress } from "@/components/ui/progress"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { useBotId } from "@/contexts/personal-agent-context"
import {
  personalAgentCompact,
  personalAgentResumeAutoCompact,
  personalAgentSettingsPatch,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { formatContextWindowPercent } from "@/lib/context-window"
import { formatTokenCount } from "@/lib/token-format"
import {
  CACHE_HIT_RATE_DIGITS,
  cacheHitRatio,
  formatPercent,
} from "@/lib/token-usage"
import type { PersonalAgentSnapshot } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime-store"

import { PANEL_SURFACE } from "../../panel-section"
import { useWhen } from "./runtime-card"

/** Where the threshold can be set from here: off, and the handful of
 *  percentages people actually pick (settings still takes any number). */
const COMPACT_AT = [0, 30, 50, 70, 85] as const

/** How full the context is: shadcn's progress bar, amber past the
 *  auto-compaction threshold, which is a tick across it. */
function ContextMeter({
  percent,
  threshold,
}: {
  percent: number | null
  threshold: number
}) {
  const ratio = percent == null ? 0 : Math.min(100, Math.max(0, percent))
  const hot = percent != null && threshold > 0 && percent >= threshold
  return (
    <div className="relative">
      <Progress
        value={percent == null ? null : Math.round(ratio)}
        // shadcn's bar draws the value but leaves it off the root.
        aria-valuenow={percent == null ? undefined : Math.round(ratio)}
        className={cn(
          // Filled from the reading's start in either direction.
          "h-1.5 bg-foreground/10 rtl:-scale-x-100",
          hot && "[&>[data-slot=progress-indicator]]:bg-amber-500"
        )}
      />
      {threshold > 0 && threshold < 100 ? (
        <span
          aria-hidden
          className="absolute -top-1 h-3.5 w-0.5 -translate-x-1/2 rounded-full bg-foreground/50 ring-2 ring-card rtl:translate-x-1/2"
          style={{ insetInlineStart: `${threshold}%` }}
        />
      ) : null}
    </div>
  )
}

/** The context, a card of its own: how full it is in its head, the meter
 *  under it with its scale — 0, where codeg compacts it, 100% — then the
 *  figures behind that reading, what the reading comes from, the last
 *  compaction and, when compaction stopped working for this session, the way
 *  to resume it. */
export function ContextSection({
  snapshot,
  readOnly,
}: {
  snapshot: PersonalAgentSnapshot
  readOnly: boolean
}) {
  const t = useTranslations("PersonalAgent.status")
  const to = useTranslations("PersonalAgent.overview")
  const tt = useTranslations("Folder.statusBar.tokens")
  const when = useWhen()
  const [resuming, setResuming] = useState(false)
  const [compacting, setCompacting] = useState(false)
  const [setting, setSetting] = useState(false)
  const botId = useBotId()
  const { status } = snapshot
  const seg = status.segment
  const last = status.last_compaction
  const percent = status.usage?.percent ?? null
  const threshold = status.auto_compact_percent
  const marked = threshold > 0 && threshold < 100

  // The session's own token breakdown, where it is already in hand: the row
  // under a conversation's composer keeps it per conversation, and the
  // assistant's session is a conversation like any other. Absent (the session
  // was never opened in a panel), the card shows the window alone rather than
  // a breakdown of nothing.
  const conversationId = seg?.conversation_id ?? null
  const stats = useConversationRuntimeStore((s) =>
    conversationId != null
      ? (s.byConversationId.get(conversationId)?.sessionStats ?? null)
      : null
  )
  const spent = stats?.total_usage ?? null
  const spentTotal = spent
    ? spent.input_tokens +
      spent.output_tokens +
      spent.cache_creation_input_tokens +
      spent.cache_read_input_tokens
    : 0
  // All-zero counters are "nobody said", not "nothing was spent" — the same
  // judgement the composer's own popover makes.
  const hasSpend = spent != null && spentTotal > 0
  const grandTotal =
    stats?.total_tokens != null && stats.total_tokens > 0
      ? stats.total_tokens
      : hasSpend
        ? spentTotal
        : null
  const hasCacheActivity =
    hasSpend &&
    (spent?.cache_read_input_tokens ?? 0) +
      (spent?.cache_creation_input_tokens ?? 0) >
      0
  const cacheHit =
    hasSpend && hasCacheActivity && spent
      ? cacheHitRatio(
          spent.input_tokens,
          spent.cache_creation_input_tokens,
          spent.cache_read_input_tokens
        )
      : null
  const used = status.usage?.used ?? stats?.context_window_used_tokens ?? null
  const size = status.usage?.size ?? stats?.context_window_max_tokens ?? null

  // Always the five rows: a figure nobody has read yet is a dash, not a row
  // that disappears and comes back — the same block, filled in once the
  // session has been opened and its spend recorded.
  const tokenRows: {
    key: "input" | "output" | "cacheRead" | "cacheWrite" | "total"
    value: number | null
  }[] = [
    { key: "input", value: hasSpend && spent ? spent.input_tokens : null },
    { key: "output", value: hasSpend && spent ? spent.output_tokens : null },
    {
      key: "cacheRead",
      value: hasSpend && spent ? spent.cache_read_input_tokens : null,
    },
    {
      key: "cacheWrite",
      value: hasSpend && spent ? spent.cache_creation_input_tokens : null,
    },
    { key: "total", value: grandTotal },
  ]

  const compactNow = () => {
    setCompacting(true)
    personalAgentCompact(botId)
      .catch((e) => toast.error(toErrorMessage(e)))
      .finally(() => setCompacting(false))
  }

  const setThreshold = (value: number) => {
    setSetting(true)
    personalAgentSettingsPatch(
      [{ key: "own.auto_compact_percent", value }],
      botId
    )
      .catch((e) => toast.error(toErrorMessage(e)))
      .finally(() => setSetting(false))
  }

  return (
    <section
      data-pa-context
      className={cn(PANEL_SURFACE, "flex min-w-0 flex-col gap-3 p-4")}
    >
      <div className="flex min-w-0 items-center justify-between gap-2">
        <h3 className="min-w-0 truncate text-sm font-semibold">
          {t("context")}
        </h3>
        {/* No reading: a dash, the card says why. */}
        <span
          data-pa-context-reading
          className="shrink-0 text-sm font-medium tabular-nums"
        >
          {percent == null ? "—" : `${Math.round(percent)}%`}
        </span>
      </div>
      <div className="flex min-w-0 flex-col gap-1.5">
        <ContextMeter percent={percent} threshold={threshold} />
        {/* Its scale: the ends, and where codeg compacts it — an end left
            out where the mark's words would run into it. */}
        <div
          aria-hidden
          className="relative h-4 text-[0.6875rem] leading-4 text-muted-foreground tabular-nums"
        >
          {!marked || threshold >= 15 ? (
            <span className="absolute start-0">0</span>
          ) : null}
          {marked ? (
            <span
              className="absolute -translate-x-1/2 whitespace-nowrap rtl:translate-x-1/2"
              style={{ insetInlineStart: `${threshold}%` }}
            >
              {t("thresholdMark", { percent: threshold })}
            </span>
          ) : null}
          {!marked || threshold <= 85 ? (
            <span className="absolute end-0">100%</span>
          ) : null}
        </div>
      </div>
      {/* The window, in the same words the composer's own popover uses. */}
      <div
        data-pa-context-window
        className="flex min-w-0 flex-col gap-1.5 rounded-xl bg-foreground/[0.04] px-3 py-2.5"
      >
        <div className="flex items-center justify-between gap-2 text-xs font-medium whitespace-nowrap">
          <span>{tt("contextWindow")}</span>
          <span className="shrink-0 tabular-nums">
            {formatContextWindowPercent(percent)}
          </span>
        </div>
        <div className="flex items-center justify-between gap-2 text-xs leading-none text-muted-foreground">
          <span>{tt("usedMax")}</span>
          <span className="tabular-nums">
            {used != null && size != null
              ? `${formatTokenCount(used)} / ${formatTokenCount(size)}`
              : "—"}
          </span>
        </div>
        <div className="flex items-center justify-between gap-2 text-xs leading-none text-muted-foreground">
          <span className="whitespace-nowrap">{tt("cacheHit")}</span>
          <span className="shrink-0 tabular-nums">
            {cacheHit != null
              ? formatPercent(cacheHit, CACHE_HIT_RATE_DIGITS)
              : "—"}
          </span>
        </div>
        <div className="mt-0.5">
          <div className="mb-1 text-xs leading-none font-medium">
            {tt("tokenUsage")}
          </div>
          <div className="space-y-0">
            {tokenRows.map((row) => (
              <div
                key={row.key}
                className={cn(
                  "flex items-center justify-between py-0.5 text-xs leading-none",
                  row.key === "total"
                    ? "mt-0.5 border-t border-border pt-1 font-medium"
                    : "text-muted-foreground"
                )}
              >
                <span>{tt(row.key)}</span>
                <span className="tabular-nums">
                  {row.value != null ? formatTokenCount(row.value) : "—"}
                </span>
              </div>
            ))}
          </div>
        </div>
      </div>
      {/* What it does about it: tidy the context now, or move where codeg
          does it by itself. */}
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <Button
          variant="outline"
          size="xs"
          className="gap-1 bg-background"
          disabled={readOnly || compacting || !seg || status.turn != null}
          onClick={compactNow}
          data-pa-context-compact
        >
          <Shrink aria-hidden />
          {t("compactNow")}
        </Button>
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="outline"
              size="xs"
              className="gap-1 bg-background"
              disabled={readOnly || setting}
              data-pa-context-compact-at
            >
              <Percent aria-hidden />
              {threshold > 0
                ? t("compactAt", { percent: threshold })
                : t("compactAtOff")}
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="start" className="min-w-52">
            <DropdownMenuLabel className="text-xs font-normal text-muted-foreground">
              {t("compactAtHint")}
            </DropdownMenuLabel>
            <DropdownMenuRadioGroup
              value={String(threshold)}
              onValueChange={(value) => setThreshold(Number(value))}
            >
              {COMPACT_AT.map((n) => (
                <DropdownMenuRadioItem key={n} value={String(n)}>
                  {n === 0
                    ? t("compactAtOff")
                    : t("compactAtOption", { percent: n })}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <div className="flex min-w-0 flex-col gap-0.5">
        {/* Where it compacts, in words: for a screen reader where the scale
            marks it; for everyone where it does not. */}
        <p
          className={
            marked ? "sr-only" : "text-xs leading-5 text-muted-foreground"
          }
        >
          {threshold > 0
            ? t("threshold", { percent: threshold })
            : t("thresholdOff")}
        </p>
        <p className="text-xs leading-5 text-muted-foreground">
          {status.usage
            ? t("usageValue", {
                percent: Math.round(status.usage.percent),
                source: t(`usageSource.${status.usage.source}`),
              })
            : status.connected
              ? t("usageUnknown")
              : t("usageUnknownOffline")}
        </p>
        {last ? (
          <p className="text-xs leading-5 text-muted-foreground">
            {to("lastCompaction", {
              when: when(last.at),
              outcome: t(`compactionStatus.${last.status}`),
              range:
                last.before_percent != null && last.after_percent != null
                  ? ` · ${Math.round(last.before_percent)}% → ${Math.round(last.after_percent)}%`
                  : "",
            })}
          </p>
        ) : null}
        {seg?.auto_compact_paused ? (
          <div className="mt-1.5 flex items-center justify-between gap-2 rounded-xl bg-amber-500/10 px-3 py-2 text-xs">
            <span className="text-amber-800 dark:text-amber-200">
              {t("paused")}
            </span>
            <Button
              variant="outline"
              size="xs"
              className="gap-1 bg-background"
              disabled={resuming || readOnly}
              onClick={() => {
                setResuming(true)
                personalAgentResumeAutoCompact(botId)
                  .catch((e) => toast.error(toErrorMessage(e)))
                  .finally(() => setResuming(false))
              }}
            >
              <Play aria-hidden />
              {t("resume")}
            </Button>
          </div>
        ) : null}
      </div>
    </section>
  )
}
