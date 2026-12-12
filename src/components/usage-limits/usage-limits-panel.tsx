"use client"

import { Gauge, RefreshCw, SlidersHorizontal } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { useEffect, useMemo, useState } from "react"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { SegmentedFilter } from "@/components/token-usage/token-usage-filters"
import { Button } from "@/components/ui/button"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { usageLimitsRefresh } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentUsageRow } from "@/lib/types"
import { refreshWait, sortReports, timeAgo } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"
import { useNotApplicableText } from "./not-applicable"
import { UsageLimitCard } from "./usage-limit-card"
import { UsageLimitsSettingsDialog } from "./usage-limits-settings-dialog"

/**
 * The Subscription limits page's body: one card per account the
 * enabled agents draw on, the agents that have none, and the page's own
 * toolbar (used / left, last update, refresh all, settings).
 *
 * Reads happen only while someone looks: this page watches while on screen
 * (`useUsageLimitsStore.watch`), and the backend reads whatever is due.
 */
export function UsageLimitsPanel() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const snapshot = useUsageLimitsStore((s) => s.snapshot)
  const watch = useUsageLimitsStore((s) => s.watch)
  const offer = useUsageLimitsStore((s) => s.offer)
  const readout = useUsageViewPrefs((s) => s.readout)
  const setReadout = useUsageViewPrefs((s) => s.setReadout)
  const { agents } = useAcpAgents()
  const notApplicableText = useNotApplicableText()
  const [settingsOpen, setSettingsOpen] = useState(false)
  const now = useNow(30_000)

  useEffect(() => watch(), [watch])

  // The backend skips a location read too recently (or told to wait), and
  // answers with nothing changed: when none of the asked-for ones started,
  // say why and for how long rather than look dead.
  const refresh = (ids?: string[]) => {
    usageLimitsRefresh({ ids, manual: true })
      .then((next) => {
        offer(next)
        const asked = next.reports.filter((r) => !ids || ids.includes(r.id))
        if (asked.length === 0 || asked.some((r) => r.fetching)) return
        const at = Date.now()
        const wait = Math.min(...asked.map((r) => refreshWait(r, at)))
        if (wait <= 0) return
        const seconds = Math.ceil(wait / 1000)
        toast.info(
          seconds < 120
            ? t("refreshWaitSeconds", { seconds })
            : t("refreshWaitMinutes", { minutes: Math.ceil(seconds / 60) })
        )
      })
      .catch((error) => toast.error(toErrorMessage(error)))
  }

  // Only agents this window lists, enabled and installed.
  const rows = useMemo(() => {
    const shown = new Set(
      agents.filter((a) => a.enabled && a.available).map((a) => a.agent_type)
    )
    return (snapshot?.agents ?? []).filter((row) => shown.has(row.agent_type))
  }, [agents, snapshot])

  const reports = useMemo(
    () => (snapshot ? sortReports(snapshot.reports) : []),
    [snapshot]
  )
  const without = rows.filter((row) => row.status.kind !== "report")
  const updates = reports
    .map((r) => r.live_at ?? r.succeeded_at)
    .filter((at): at is string => at !== null)
    .sort()
  const lastUpdate = updates[updates.length - 1]
  const anyFetching = reports.some((r) => r.fetching)

  if (!snapshot) {
    return <div className="h-full" aria-busy="true" />
  }

  // The toolbar keeps the list's scrollbar gutter, so the centred column
  // stays lined up with the cards whether or not the list has a scrollbar.
  const toolbar = (
    <div className="shrink-0 overflow-hidden p-4 [scrollbar-gutter:stable]">
      <div className="mx-auto flex w-full max-w-6xl flex-wrap items-center gap-2">
        <SegmentedFilter
          ariaLabel={t("readoutLabel")}
          value={readout}
          onChange={setReadout}
          options={[
            { value: "used", label: t("readoutUsed") },
            { value: "left", label: t("readoutLeft") },
          ]}
        />
        <div className="ms-auto flex flex-wrap items-center justify-end gap-2">
          {lastUpdate ? (
            <span className="text-xs text-muted-foreground">
              {t("updatedAgo", { ago: timeAgo(lastUpdate, now, locale) })}
            </span>
          ) : null}
          <Button
            type="button"
            variant="ghost"
            className="h-8 rounded-full bg-muted/70 px-3 text-[0.8125rem] text-muted-foreground hover:bg-muted hover:text-foreground"
            disabled={!snapshot.settings.enabled || reports.length === 0}
            onClick={() => refresh()}
          >
            <span
              aria-hidden="true"
              className={
                anyFetching ? "inline-flex animate-spin" : "inline-flex"
              }
            >
              <RefreshCw />
            </span>
            {t("refreshAll")}
          </Button>
          <Button
            type="button"
            className="h-8 rounded-full px-3 text-[0.8125rem]"
            onClick={() => setSettingsOpen(true)}
          >
            <SlidersHorizontal />
            {t("settingsTitle")}
          </Button>
        </div>
      </div>
    </div>
  )

  return (
    <div className="flex h-full min-h-0 flex-col">
      {toolbar}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pb-6 [scrollbar-gutter:stable]">
        <div className="mx-auto w-full max-w-6xl">
          {!snapshot.settings.enabled ? (
            <EmptyState
              title={t("disabledTitle")}
              hint={t("disabledHint")}
              action={
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() => setSettingsOpen(true)}
                >
                  {t("openSettings")}
                </Button>
              }
            />
          ) : reports.length === 0 ? (
            <EmptyState title={t("noneTitle")} hint={t("noneHint")} />
          ) : (
            <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
              {reports.map((report) => (
                <UsageLimitCard
                  key={report.id}
                  report={report}
                  readout={readout}
                  now={now}
                  onRefresh={(id) => refresh([id])}
                />
              ))}
            </div>
          )}

          {snapshot.settings.enabled && without.length > 0 ? (
            <NotApplicableList rows={without} describe={notApplicableText} />
          ) : null}
        </div>
      </div>
      <UsageLimitsSettingsDialog
        open={settingsOpen}
        onOpenChange={setSettingsOpen}
        snapshot={snapshot}
        rows={rows}
      />
    </div>
  )
}

function NotApplicableList({
  rows,
  describe,
}: {
  rows: AgentUsageRow[]
  describe: ReturnType<typeof useNotApplicableText>
}) {
  const t = useTranslations("UsageLimits")
  return (
    <section className="mt-6" data-testid="usage-limits-not-applicable">
      <div className="divide-y divide-border overflow-hidden rounded-xl border border-border bg-card">
        <h2 className="bg-muted/50 px-3 py-2 text-[0.8125rem] font-semibold">
          {t("naTitle")}
        </h2>
        {rows.map((row) => (
          <div
            key={row.agent_type}
            className="flex items-center gap-2.5 px-3 py-2 text-[0.8125rem]"
          >
            <AgentIcon agentType={row.agent_type} className="size-4 shrink-0" />
            <span className="shrink-0">{getAgentLabel(row.agent_type)}</span>
            <span className="min-w-0 truncate text-xs text-muted-foreground">
              {row.status.kind === "not_applicable"
                ? describe(row.status.reason)
                : t("agentOff")}
            </span>
          </div>
        ))}
      </div>
    </section>
  )
}

function EmptyState({
  title,
  hint,
  action,
}: {
  title: string
  hint: string
  action?: React.ReactNode
}) {
  return (
    <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed border-border px-6 py-12 text-center">
      <Gauge className="size-6 text-muted-foreground" aria-hidden="true" />
      <div className="text-[0.8125rem] font-medium">{title}</div>
      <p className="max-w-md text-xs leading-relaxed text-muted-foreground">
        {hint}
      </p>
      {action}
    </div>
  )
}
