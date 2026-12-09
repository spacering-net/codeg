"use client"

import { ChevronRight, Gauge, RefreshCw } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type PointerEvent,
} from "react"
import { toast } from "sonner"

import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { useIsMac } from "@/hooks/use-is-mac"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { usageLimitsRefresh } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import {
  getCustomAgentDisplayVersion,
  subscribeCustomAgentDisplay,
} from "@/lib/custom-agents"
import { formatShortcutLabel } from "@/lib/keyboard-shortcuts"
import { AGENT_DISPLAY_ORDER } from "@/lib/types"
import {
  compactAccountBadge,
  figuresOf,
  headlineWindows,
  maskAccount,
  popoverWindows,
  refreshWait,
  reportsInAgentOrder,
  shownPercent,
  timeAgo,
  usageTone,
} from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { useUsageViewPrefs } from "@/lib/usage-limits/view-prefs"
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
  useWindowLabel,
} from "./usage-limit-card"

/** Windows an account shows in the bubble; the page has the rest. */
const WINDOWS_PER_ACCOUNT = 4
/** Mouse hover-intent open delay so passing over the bottom bar does not flash
 *  the popover when moving toward the dock/taskbar. */
const HOVER_OPEN_MS = 300
/** Grace period while moving the pointer between trigger and popover content. */
const HOVER_CLOSE_MS = 180

/**
 * A status-bar entry's look: a capsule on hover, or while its bubble is open,
 * as the SRN entry at the bar's leading end is.
 */
export const STATUS_BAR_CAPSULE =
  "flex h-6 items-center gap-1.5 rounded-full px-2 transition-colors outline-none hover:bg-foreground/10 hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50 aria-expanded:bg-foreground/10 aria-expanded:text-foreground"

/**
 * The status bar's limits entry (plan §9.2), beside "N conversations". With
 * figures to show it is each account's primary account-wide headline window,
 * in the agents' order and as many as fit, one capsule; hovering previews the
 * bubble, clicking pins/toggles it (touch ignores hover); without (no account
 * yet, or none read) it is "Limits", and a click opens the limits page. While
 * it shows it counts as someone looking, so the figures refresh as they do on
 * the page. Nothing when the reads or the summary are switched off.
 */
export function UsageLimitsStatusSummary() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const snapshot = useUsageLimitsStore((s) => s.snapshot)
  const ensure = useUsageLimitsStore((s) => s.ensure)
  const watch = useUsageLimitsStore((s) => s.watch)
  const offer = useUsageLimitsStore((s) => s.offer)
  const readout = useUsageViewPrefs((s) => s.readout)
  const statusBarHeadline = useUsageViewPrefs((s) => s.statusBarHeadline)
  const showScopedDot = useUsageViewPrefs((s) => s.showScopedDot)
  const hoverPreview = useUsageViewPrefs((s) => s.hoverPreview)
  const { setRoute } = useWorkbenchRoute()
  const { shortcuts } = useShortcutSettings()
  const isMac = useIsMac()
  const [open, setOpen] = useState(false)
  const openedByRef = useRef<"hover" | "click" | null>(null)
  // Remember the trigger mode across close so hover previews never steal or
  // return keyboard focus away from the chat composer.
  const lastOpenedByRef = useRef<"hover" | "click" | null>(null)
  const openTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const closeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const problemText = useProblemText()
  const headlineBalance = useHeadlineBalance()
  const reportTitle = useReportTitle()
  const windowLabel = useWindowLabel()
  const now = useNow(30_000)

  useSyncExternalStore(
    subscribeCustomAgentDisplay,
    getCustomAgentDisplayVersion,
    getCustomAgentDisplayVersion
  )

  const clearTimers = useCallback(() => {
    if (openTimerRef.current !== null) {
      clearTimeout(openTimerRef.current)
      openTimerRef.current = null
    }
    if (closeTimerRef.current !== null) {
      clearTimeout(closeTimerRef.current)
      closeTimerRef.current = null
    }
  }, [])

  useEffect(() => clearTimers, [clearTimers])

  const handleOpenChange = useCallback(
    (next: boolean) => {
      clearTimers()
      if (!next) {
        openedByRef.current = null
        setOpen(false)
        return
      }
      if (!openedByRef.current) {
        openedByRef.current = "click"
        lastOpenedByRef.current = "click"
      }
      setOpen(true)
    },
    [clearTimers]
  )

  useEffect(() => {
    if (hoverPreview) return
    if (openTimerRef.current !== null) {
      clearTimeout(openTimerRef.current)
      openTimerRef.current = null
    }
  }, [hoverPreview])

  const handleTriggerPointerEnter = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      if (!hoverPreview) return
      if (event.pointerType && event.pointerType !== "mouse") return
      if (closeTimerRef.current !== null) {
        clearTimeout(closeTimerRef.current)
        closeTimerRef.current = null
      }
      if (open) return
      if (openTimerRef.current !== null) return
      openTimerRef.current = setTimeout(() => {
        openTimerRef.current = null
        openedByRef.current = "hover"
        lastOpenedByRef.current = "hover"
        setOpen(true)
      }, HOVER_OPEN_MS)
    },
    [hoverPreview, open]
  )

  const handlePointerLeave = useCallback((event: PointerEvent<HTMLElement>) => {
    if (event.pointerType && event.pointerType !== "mouse") return
    if (openTimerRef.current !== null) {
      clearTimeout(openTimerRef.current)
      openTimerRef.current = null
    }
    if (openedByRef.current !== "hover") return
    closeTimerRef.current = setTimeout(() => {
      closeTimerRef.current = null
      if (openedByRef.current === "hover") {
        openedByRef.current = null
        setOpen(false)
      }
    }, HOVER_CLOSE_MS)
  }, [])

  const handleContentPointerEnter = useCallback(
    (event: PointerEvent<HTMLDivElement>) => {
      if (event.pointerType && event.pointerType !== "mouse") return
      if (closeTimerRef.current !== null) {
        clearTimeout(closeTimerRef.current)
        closeTimerRef.current = null
      }
    },
    []
  )

  // Clicking while previewing on hover pins the bubble open instead of
  // slamming it shut on the user's click.
  const handleTriggerClick = useCallback(() => {
    clearTimers()
    if (open && openedByRef.current === "hover") {
      openedByRef.current = "click"
      lastOpenedByRef.current = "click"
      setOpen(true)
    } else if (!open) {
      openedByRef.current = "click"
      lastOpenedByRef.current = "click"
      setOpen(true)
    } else {
      openedByRef.current = null
      lastOpenedByRef.current = "click"
      setOpen(false)
    }
  }, [clearTimers, open])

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
  const headlines = useMemo(
    () => headlineWindows(reports, statusBarHeadline),
    [reports, statusBarHeadline]
  )

  if (!on) return null

  const sourceCounts = new Map<string, number>()
  for (const report of reports) {
    sourceCounts.set(report.source, (sourceCounts.get(report.source) ?? 0) + 1)
  }

  // Each read account's figure: its chosen headline window, or, with balances
  // only (credits, money left), its headline balance.
  const tight = headlines.flatMap(({ report, window, exhaustedScoped }) => {
    const visibleExhausted = showScopedDot ? exhaustedScoped : []
    const badge = compactAccountBadge(
      report,
      sourceCounts.get(report.source) ?? 1
    )
    if (window) {
      return [
        {
          report,
          badge,
          text: `${shownPercent(window.used_percent, readout)}%`,
          tone: usageTone(window.used_percent),
          exhaustedScoped: visibleExhausted,
        },
      ]
    }
    const figures = figuresOf(report.state)
    const balance = figures ? headlineBalance(figures) : null
    return balance
      ? [
          {
            report,
            badge,
            text: balance,
            tone: "ok" as const,
            exhaustedScoped: visibleExhausted,
          },
        ]
      : []
  })

  const limitsShortcut = shortcuts.open_usage_limits
    ? formatShortcutLabel(shortcuts.open_usage_limits, isMac)
    : ""

  const openPage = () => {
    clearTimers()
    openedByRef.current = null
    setOpen(false)
    setRoute("usageLimits")
  }

  const refreshAll = () => {
    usageLimitsRefresh({ manual: true })
      .then((next) => {
        offer(next)
        if (next.reports.length === 0 || next.reports.some((r) => r.fetching)) {
          return
        }
        const at = Date.now()
        const wait = Math.min(...next.reports.map((r) => refreshWait(r, at)))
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

  if (reports.length === 0) {
    return (
      <button
        type="button"
        onClick={openPage}
        aria-label={t("summaryLabel")}
        title={
          limitsShortcut
            ? `${t("summaryTitle")} (${limitsShortcut})`
            : t("summaryTitle")
        }
        data-testid="usage-limits-status-summary"
        className={STATUS_BAR_CAPSULE}
      >
        <Gauge className="h-3 w-3" aria-hidden="true" />
        <span>{t("tabLimits")}</span>
      </button>
    )
  }
  const updates = reports
    .map((r) => r.live_at ?? r.succeeded_at)
    .filter((at): at is string => at !== null)
    .sort()
  const lastUpdate = updates[updates.length - 1]
  const anyFetching = reports.some((r) => r.fetching)
  const scopedNotes = tight.flatMap(({ exhaustedScoped }) =>
    exhaustedScoped.length > 0
      ? [
          t("scopedLimitReached", {
            limits: exhaustedScoped.map(windowLabel).join(", "),
          }),
        ]
      : []
  )
  const triggerAriaLabel =
    scopedNotes.length > 0
      ? `${t("summaryTitle")} (${scopedNotes.join("; ")})`
      : t("summaryTitle")

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={triggerAriaLabel}
          data-testid="usage-limits-status-summary"
          className={cn(STATUS_BAR_CAPSULE, "min-w-0")}
          onPointerEnter={handleTriggerPointerEnter}
          onPointerLeave={handlePointerLeave}
          onClick={(event) => {
            // Prevent Radix PopoverTrigger's own toggle from colliding with
            // hover-to-pin handling while keeping keyboard Enter/Space intact.
            event.preventDefault()
            handleTriggerClick()
          }}
        >
          {tight.length === 0 ? (
            <>
              <Gauge className="h-3 w-3" aria-hidden="true" />
              <span>{t("tabLimits")}</span>
            </>
          ) : (
            // As many accounts as the bar has room for: one that does not
            // fit wraps onto a second line, which the fixed height hides.
            <span className="flex h-4 min-w-0 flex-wrap items-center gap-x-1.5 overflow-hidden">
              {tight.map(
                ({ report, badge, text, tone, exhaustedScoped }, index) => {
                  const scopedTip =
                    exhaustedScoped.length > 0
                      ? t("scopedLimitReached", {
                          limits: exhaustedScoped.map(windowLabel).join(", "),
                        })
                      : undefined
                  return (
                    <span
                      key={report.id}
                      data-testid="usage-limits-summary-item"
                      title={scopedTip}
                      // Shrinks only when alone on its row and still too
                      // wide: the figure then ends in "…", not mid-number.
                      className="flex h-4 min-w-0 items-center gap-1.5"
                    >
                      {index > 0 ? (
                        <span
                          className="shrink-0 opacity-50"
                          aria-hidden="true"
                        >
                          ·
                        </span>
                      ) : null}
                      <span className="flex min-w-0 items-center gap-1">
                        <UsageReportIcon report={report} className="size-3" />
                        {badge ? (
                          <span
                            data-testid="usage-limits-summary-badge"
                            className="shrink-0 text-[0.625rem] font-medium text-muted-foreground"
                          >
                            {badge}
                          </span>
                        ) : null}
                        <span
                          className={cn(
                            "truncate tabular-nums",
                            tone !== "ok" &&
                              cn("font-semibold", TONE_TEXT[tone])
                          )}
                        >
                          {text}
                        </span>
                        {exhaustedScoped.length > 0 ? (
                          <span
                            data-testid="usage-limits-scoped-dot"
                            aria-hidden="true"
                            className="size-1.5 shrink-0 rounded-full bg-amber-500"
                          />
                        ) : null}
                      </span>
                    </span>
                  )
                }
              )}
            </span>
          )}
        </button>
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="start"
        className="w-[23rem] max-w-[calc(100vw-1rem)] gap-0 p-3"
        onOpenAutoFocus={(event) => {
          if (lastOpenedByRef.current === "hover") event.preventDefault()
        }}
        onCloseAutoFocus={(event) => {
          if (lastOpenedByRef.current === "hover") event.preventDefault()
        }}
        onPointerEnter={handleContentPointerEnter}
        onPointerLeave={handlePointerLeave}
      >
        <div className="mb-2.5 flex items-center gap-2">
          <span className="text-[0.8125rem] font-semibold">
            {t("summaryTitle")}
          </span>
          {lastUpdate ? (
            <span className="ms-auto text-[0.6875rem] text-muted-foreground">
              {t("updatedAgo", { ago: timeAgo(lastUpdate, now, locale) })}
            </span>
          ) : (
            <span className="ms-auto" />
          )}
          <button
            type="button"
            disabled={anyFetching}
            onClick={refreshAll}
            title={t("refreshAll")}
            aria-label={t("refreshAll")}
            className="inline-flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground disabled:opacity-50"
          >
            <RefreshCw
              className={cn("size-3", anyFetching && "animate-spin")}
            />
          </button>
        </div>
        <div className="flex max-h-96 flex-col gap-3 overflow-y-auto pe-0.5">
          {reports.map((report) => {
            const figures = figuresOf(report.state)
            const windows = figures
              ? popoverWindows(figures.windows, WINDOWS_PER_ACCOUNT)
              : []
            const balance =
              figures && windows.length === 0 ? headlineBalance(figures) : null
            const note =
              report.state.kind === "unavailable"
                ? problemText(report.state.problem, now)
                : report.state.kind === "not_fetched"
                  ? report.fetching
                    ? t("fetching")
                    : report.refresh === "manual"
                      ? t("notFetchedManual")
                      : t("notFetched")
                  : null
            const sameSource = (sourceCounts.get(report.source) ?? 1) > 1
            return (
              <div key={report.id} data-testid="usage-limits-summary-account">
                <div className="flex items-center gap-1.5 text-xs">
                  <UsageReportIcon report={report} className="size-3.5" />
                  <span className="truncate font-medium">
                    {reportTitle(report, reports)}
                  </span>
                  {sameSource && report.account_label ? (
                    <span className="min-w-0 truncate text-[0.6875rem] text-muted-foreground">
                      {maskAccount(report.account_label)}
                    </span>
                  ) : null}
                  {report.plan_label ? (
                    <span className="shrink-0 rounded border border-border px-1 text-[0.625rem] text-muted-foreground">
                      {report.plan_label}
                    </span>
                  ) : null}
                  {balance ? (
                    <span className="ms-auto shrink-0 tabular-nums">
                      {balance}
                    </span>
                  ) : null}
                </div>
                {note && windows.length === 0 ? (
                  <p className="mt-1 line-clamp-3 text-xs text-muted-foreground">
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
          className="-mx-3 mt-3 -mb-3 flex w-[calc(100%+1.5rem)] items-center gap-2 rounded-b-2xl border-t border-border px-3 py-2.5 text-xs text-muted-foreground outline-hidden transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground"
        >
          <span>{t("openLimitsPage")}</span>
          {limitsShortcut ? (
            <kbd
              aria-hidden="true"
              className="ms-auto rounded border border-border/80 bg-muted/60 px-1.5 py-0.5 font-mono text-[0.625rem] leading-none text-muted-foreground"
            >
              {limitsShortcut}
            </kbd>
          ) : null}
          <ChevronRight
            className={cn(
              "size-3.5 rtl:rotate-180",
              !limitsShortcut && "ms-auto"
            )}
          />
        </button>
      </PopoverContent>
    </Popover>
  )
}
