"use client"

import { ChevronRight, Gauge } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { useEffect, useMemo, useState } from "react"

import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { AGENT_DISPLAY_ORDER } from "@/lib/types"
import {
  figuresOf,
  headlineWindows,
  reportsInAgentOrder,
  shownPercent,
  timeAgo,
  usageTone,
} from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
import { STATUS_BAR_LABEL } from "@/components/layout/status-bar-layout"
import { cn } from "@/lib/utils"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import {
  TONE_TEXT,
  UsageReportIcon,
  WindowBar,
  reportIconAgent,
  useHeadlineBalance,
  useProblemText,
  useReportTitle,
} from "./usage-limit-card"
import {
  UsageReportRefreshButton,
  useUsageLimitsRefresh,
} from "./usage-refresh"

/** Windows an account shows in the bubble; the page has the rest. */
const WINDOWS_PER_ACCOUNT = 2

/**
 * A status-bar entry's look: a capsule on hover, or while its bubble is open,
 * as the SRN entry at the bar's leading end is.
 */
export const STATUS_BAR_CAPSULE =
  "flex h-6 items-center gap-1.5 rounded-4xl px-2 transition-colors outline-none hover:bg-foreground/10 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50 aria-expanded:bg-foreground/10 aria-expanded:text-foreground"

/**
 * The status bar's limits entry (plan §9.2), beside "N conversations". With
 * figures to show it is each account's most strained window, in the agents'
 * order and as many as fit, one capsule; when `reports.length > 0` (even if
 * `tight.length === 0`, e.g. a sole unfetched manual account) it shows
 * "Limits" and a click opens the bubble listing every account in the same
 * order; only when `reports.length === 0` (no account yet) does a click
 * navigate directly to the limits page. While it shows it counts as someone
 * looking, so the figures refresh as they do on the page. Nothing when the
 * reads or the summary are switched off.
 */
export function UsageLimitsStatusSummary() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const snapshot = useUsageLimitsStore((s) => s.snapshot)
  const ensure = useUsageLimitsStore((s) => s.ensure)
  const watch = useUsageLimitsStore((s) => s.watch)
  const readout = useUsageViewPrefs((s) => s.readout)
  const { setRoute } = useWorkbenchRoute()
  const [open, setOpen] = useState(false)
  const problemText = useProblemText()
  const headlineBalance = useHeadlineBalance()
  const reportTitle = useReportTitle()
  const now = useNow(30_000)
  const { refresh, isPending } = useUsageLimitsRefresh()

  // Watched whenever the summary is switched on, accounts or not: the
  // backend's look for logins rides on the same ask, so one signed in later
  // still turns up.
  const on =
    snapshot !== null &&
    snapshot.settings.enabled &&
    snapshot.settings.status_bar

  // Until a first snapshot arrives (the backend may not answer at once), ask
  // again now and then; reading a snapshot reads no limits.
  const loaded = snapshot !== null
  useEffect(() => {
    ensure()
    if (loaded) return
    const id = window.setInterval(ensure, 60_000)
    return () => window.clearInterval(id)
  }, [ensure, loaded])
  useEffect(() => (on ? watch() : undefined), [on, watch])

  // The agents' own order, as the new-conversation page lists them; the
  // built-in order until that list arrives.
  const { agents } = useAcpAgents()
  const reports = useMemo(() => {
    if (!snapshot) return []
    const order =
      agents.length > 0 ? agents.map((a) => a.agent_type) : AGENT_DISPLAY_ORDER
    return reportsInAgentOrder(snapshot.reports, order, reportIconAgent)
  }, [snapshot, agents])
  const headlines = useMemo(() => headlineWindows(reports), [reports])

  if (!on) return null

  // Each read account's figure: its most strained window, or, with balances
  // only (credits, money left), its headline balance.
  const tight = headlines.flatMap(({ report, window }) => {
    if (window) {
      return [
        {
          report,
          text: `${shownPercent(window.used_percent, readout)}%`,
          tone: usageTone(window.used_percent),
        },
      ]
    }
    const figures = figuresOf(report.state)
    const balance = figures ? headlineBalance(figures) : null
    return balance ? [{ report, text: balance, tone: "ok" as const }] : []
  })

  const openPage = () => {
    setOpen(false)
    setRoute("usageLimits")
  }

  if (reports.length === 0) {
    return (
      <button
        type="button"
        onClick={openPage}
        aria-label={t("summaryLabel")}
        title={t("summaryTitle")}
        data-testid="usage-limits-status-summary"
        className={STATUS_BAR_CAPSULE}
      >
        <Gauge className="h-3 w-3" aria-hidden="true" />
        <span className={cn("whitespace-nowrap", STATUS_BAR_LABEL)}>
          {t("tabLimits")}
        </span>
      </button>
    )
  }
  const updates = reports
    .map((r) => r.live_at ?? r.succeeded_at)
    .filter((at): at is string => at !== null)
    .sort()
  const lastUpdate = updates[updates.length - 1]

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={t("summaryTitle")}
          data-testid="usage-limits-status-summary"
          className={cn(STATUS_BAR_CAPSULE, "min-w-0")}
        >
          {tight.length === 0 ? (
            <>
              <Gauge className="h-3 w-3" aria-hidden="true" />
              <span className={cn("whitespace-nowrap", STATUS_BAR_LABEL)}>
                {t("tabLimits")}
              </span>
            </>
          ) : (
            // As many accounts as the bar has room for: one that does not
            // fit wraps onto a second line, which the fixed height hides.
            <span
              // Cut short before the labels go (`STATUS_BAR_ELASTIC`).
              data-status-bar-elastic=""
              className="flex h-4 min-w-0 flex-wrap items-center gap-x-1.5 overflow-hidden"
            >
              {tight.map(({ report, text, tone }, index) => {
                return (
                  <span
                    key={report.id}
                    data-testid="usage-limits-summary-item"
                    // Shrinks only when alone on its row and still too
                    // wide: the figure then ends in "…", not mid-number.
                    className="flex h-4 min-w-0 items-center gap-1.5"
                  >
                    {index > 0 ? (
                      <span className="shrink-0 opacity-50" aria-hidden="true">
                        ·
                      </span>
                    ) : null}
                    <span className="flex min-w-0 items-center gap-1">
                      <UsageReportIcon report={report} className="size-3" />
                      <span
                        className={cn(
                          "truncate tabular-nums",
                          tone !== "ok" && cn("font-semibold", TONE_TEXT[tone])
                        )}
                      >
                        {text}
                      </span>
                    </span>
                  </span>
                )
              })}
            </span>
          )}
        </button>
      </PopoverTrigger>
      <PopoverContent side="top" align="start" className="w-75 gap-0 p-3">
        <div className="mb-2.5 flex items-baseline gap-2">
          <span className="text-[0.8125rem] font-semibold">
            {t("summaryTitle")}
          </span>
          {lastUpdate ? (
            <span className="ms-auto text-[0.6875rem] text-muted-foreground">
              {t("updatedAgo", { ago: timeAgo(lastUpdate, now, locale) })}
            </span>
          ) : null}
        </div>
        <div className="flex flex-col gap-3">
          {reports.map((report) => {
            const figures = figuresOf(report.state)
            const windows = figures
              ? [...figures.windows]
                  .sort((a, b) => b.used_percent - a.used_percent)
                  .slice(0, WINDOWS_PER_ACCOUNT)
              : []
            const balance =
              figures && windows.length === 0 ? headlineBalance(figures) : null
            const busy = report.fetching || isPending(report.id)
            const note =
              report.state.kind === "unavailable"
                ? problemText(report.state.problem, now)
                : report.state.kind === "not_fetched"
                  ? t(
                      busy
                        ? "fetching"
                        : report.refresh === "manual"
                          ? "notFetchedManual"
                          : "notFetched"
                    )
                  : null
            return (
              <div key={report.id} data-testid="usage-limits-summary-account">
                <div className="flex items-center gap-1.5 text-xs">
                  <UsageReportIcon report={report} className="size-3.5" />
                  <span className="truncate font-medium">
                    {reportTitle(report)}
                  </span>
                  {report.plan_label ? (
                    <span className="shrink-0 rounded border border-border px-1 text-[0.625rem] text-muted-foreground">
                      {report.plan_label}
                    </span>
                  ) : null}
                  {balance || report.refresh === "manual" ? (
                    <span className="ms-auto flex shrink-0 items-center gap-1">
                      {balance ? (
                        <span className="tabular-nums">{balance}</span>
                      ) : null}
                      {report.refresh === "manual" ? (
                        <UsageReportRefreshButton
                          report={report}
                          onRefresh={(id) => refresh([id])}
                          pending={isPending(report.id)}
                          compact
                        />
                      ) : null}
                    </span>
                  ) : null}
                </div>
                {note && windows.length === 0 ? (
                  <p
                    className={cn(
                      "mt-1 text-xs text-muted-foreground",
                      report.state.kind === "unavailable" && "line-clamp-2"
                    )}
                  >
                    {note}
                  </p>
                ) : null}
                {windows.length > 0 ? (
                  <div
                    className={cn(
                      "mt-1.5 space-y-1.5",
                      report.state.kind === "unavailable" && "opacity-60"
                    )}
                  >
                    {windows.map((window) => (
                      <WindowBar
                        key={window.id}
                        window={window}
                        readout={readout}
                        now={now}
                      />
                    ))}
                  </div>
                ) : null}
              </div>
            )
          })}
        </div>
        <button
          type="button"
          onClick={openPage}
          className="-mx-3 mt-3 -mb-3 flex w-[calc(100%+1.5rem)] items-center rounded-b-2xl border-t border-border px-3 py-2.5 text-xs text-muted-foreground outline-hidden transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground"
        >
          {t("openLimitsPage")}
          <ChevronRight className="ms-auto size-3.5 rtl:rotate-180" />
        </button>
      </PopoverContent>
    </Popover>
  )
}
