"use client"

import { useLocale, useTranslations } from "next-intl"
import { useEffect, useMemo } from "react"

import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { usageLimitsRefresh } from "@/lib/api"
import type { AgentType } from "@/lib/types"
import {
  figuresOf,
  resetClock,
  turnsDrawOnReport,
} from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
import { cn } from "@/lib/utils"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import {
  WindowBar,
  useHeadlineBalance,
  useProblemText,
  useWindowLabel,
} from "./usage-limit-card"
import {
  UsageReportRefreshButton,
  useUsageLimitsRefresh,
} from "./usage-refresh"

/**
 * The composer's context popover ends with the limits of the account this
 * conversation's agent draws on (plan §9.3): its windows, most strained
 * first, with only the nearest reset written out to keep the popover narrow.
 * Nothing for an agent with no such account, for one whose account depends
 * on the model picked (OpenCode, Pi), or with reads switched off.
 *
 * Mounted only while the popover is open; opening it is a look, so it asks
 * once for that account's read if one is due.
 *
 * `reportId`, when the caller knows it, is the report this conversation's
 * own session draws on (the login it actually runs with, which a hook may
 * have moved away from the configured one); it replaces the agent's
 * configured account. Nothing shows while that report is not listed.
 */
export function ComposerUsageLimits({
  agentType,
  reportId: sessionReportId,
}: {
  agentType: AgentType
  reportId?: string | null
}) {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const snapshot = useUsageLimitsStore((s) => s.snapshot)
  const ensure = useUsageLimitsStore((s) => s.ensure)
  const offer = useUsageLimitsStore((s) => s.offer)
  const readout = useUsageViewPrefs((s) => s.readout)
  const route = useOptionalWorkbenchRoute()
  const label = useWindowLabel()
  const problemText = useProblemText()
  const headlineBalance = useHeadlineBalance()
  const now = useNow(30_000)
  const { refresh, isPending } = useUsageLimitsRefresh()

  const report = useMemo(() => {
    if (!snapshot?.settings.enabled) return null
    // Reads switched off for this agent: nothing, whichever report the
    // session draws on (another agent sharing the login may still list it).
    if (snapshot.settings.disabled_agents.includes(agentType)) return null
    if (sessionReportId)
      return snapshot.reports.find((r) => r.id === sessionReportId) ?? null
    if (!turnsDrawOnReport(agentType)) return null
    const row = snapshot.agents.find((r) => r.agent_type === agentType)
    if (row?.status.kind !== "report") return null
    const id = row.status.report_id
    return snapshot.reports.find((r) => r.id === id) ?? null
  }, [snapshot, agentType, sessionReportId])
  const reportId = report?.id ?? null
  const reportRefresh = report?.refresh ?? null

  useEffect(() => ensure(), [ensure])
  useEffect(() => {
    if (!reportId || reportRefresh === "manual") return
    usageLimitsRefresh({ ids: [reportId] })
      .then(offer)
      .catch(() => {})
  }, [reportId, reportRefresh, offer])

  if (!report) return null

  const figures = figuresOf(report.state)
  const windows = figures
    ? [...figures.windows].sort((a, b) => b.used_percent - a.used_percent)
    : []
  const balance =
    figures && windows.length === 0 ? headlineBalance(figures) : null
  const busy = report.fetching || isPending(report.id)
  const note =
    report.state.kind === "unavailable" && windows.length === 0
      ? problemText(report.state.problem, now)
      : report.state.kind === "not_fetched" && report.refresh === "manual"
        ? t(busy ? "fetching" : "notFetchedManual")
        : null
  if (windows.length === 0 && !balance && !note) return null

  const nearest = windows
    .filter((w) => w.resets_at && Date.parse(w.resets_at) > now)
    .sort((a, b) => Date.parse(a.resets_at!) - Date.parse(b.resets_at!))[0]

  return (
    <div
      className="mt-0.5 border-t border-border pt-2"
      data-testid="composer-usage-limits"
    >
      <div className="flex items-center gap-1.5 text-xs leading-none font-medium">
        <span className="truncate">{t("summaryTitle")}</span>
        {report.plan_label ? (
          <span className="shrink-0 rounded border border-border px-1 text-[0.625rem] font-normal text-muted-foreground">
            {report.plan_label}
          </span>
        ) : null}
        {balance || report.refresh === "manual" ? (
          <span className="ms-auto flex shrink-0 items-center gap-1">
            {balance ? (
              <span className="font-normal tabular-nums">{balance}</span>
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
      {note ? (
        <p className="mt-1.5 text-xs text-muted-foreground">{note}</p>
      ) : null}
      {windows.length > 0 ? (
        <div
          className={cn(
            "mt-2 space-y-1.5",
            report.state.kind === "unavailable" && "opacity-60"
          )}
        >
          {windows.map((window) => (
            <WindowBar
              key={window.id}
              window={window}
              readout={readout}
              now={now}
              meta=""
            />
          ))}
        </div>
      ) : null}
      {nearest?.resets_at ? (
        <p className="mt-1.5 text-[0.6875rem] text-muted-foreground">
          {t("composerReset", {
            window: label(nearest),
            time: resetClock(Date.parse(nearest.resets_at), now, locale),
          })}
        </p>
      ) : null}
      {route ? (
        <button
          type="button"
          className="mt-1.5 text-[0.6875rem] text-primary hover:underline"
          onClick={() => route.setRoute("usageLimits")}
        >
          {t("viewAllLimits")}
        </button>
      ) : null}
    </div>
  )
}
