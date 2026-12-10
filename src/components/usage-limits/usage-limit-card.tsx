"use client"

import { Puzzle, RefreshCw, Wallet } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { useCallback, useSyncExternalStore } from "react"

import { AgentIcon } from "@/components/agent-icon"
import { ExtensionIcon } from "@/components/extensions/extension-icon"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import { Button } from "@/components/ui/button"
import {
  getAgentLabel,
  getCustomAgentDisplayVersion,
  subscribeCustomAgentDisplay,
} from "@/lib/custom-agents"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  MountDeclarations,
  UsageSourceContribution,
} from "@/lib/extensions/types.gen"
import {
  isCustomAgentType,
  type AgentType,
  type UsageBalance,
  type UsageFigures,
  type UsageProblem,
  type UsageReport,
  type UsageSource,
  type UsageWindow,
} from "@/lib/types"
import {
  figuresOf,
  formatMoney,
  maskAccount,
  orderWindows,
  resetPhrase,
  shownPercent,
  timeAgo,
  usageTone,
  type UsageTone,
} from "@/lib/usage-limits/format"
import type { LimitsReadout } from "@/lib/usage-limits/view-prefs"
import { cn } from "@/lib/utils"

const SOURCE_AGENT: Partial<Record<UsageSource, AgentType>> = {
  claude: "claude_code",
  codex: "codex",
  antigravity: "antigravity",
  kimi: "kimi_code",
  grok: "grok",
  cursor: "cursor",
  gemini: "gemini",
  opencode: "open_code",
  pi: "pi",
}

const SOURCE_NAME: Record<UsageSource, string> = {
  claude: "Claude",
  codex: "Codex",
  antigravity: "Antigravity",
  deep_seek: "DeepSeek",
  zhipu: "GLM",
  mini_max: "MiniMax",
  open_router: "OpenRouter",
  kimi: "Kimi Code",
  grok: "Grok",
  cursor: "Cursor",
  gemini: "Gemini",
  opencode: "OpenCode Go",
  pi: "Pi",
  // Only when nothing names the source: the backend always sends its
  // English title as `provider_name`, and `useReportTitle` names it first.
  extension: "Extension",
}

/** The agent whose icon stands for a subscription; `null` for a provider. */
export function reportIconAgent(report: UsageReport): AgentType | null {
  return SOURCE_AGENT[report.source] ?? null
}

/** A report's display title: provider name for a bound provider; the agent's
 *  own label when the report belongs solely to custom agent(s) or when several
 *  accounts share the same vendor; otherwise the vendor name. */
export function reportTitle(
  report: UsageReport,
  allReports?: readonly UsageReport[]
): string {
  if (!reportIconAgent(report)) {
    return report.provider_name ?? SOURCE_NAME[report.source]
  }
  const hasMultipleForSource =
    allReports != null &&
    allReports.filter((r) => r.source === report.source).length > 1
  const customOnly =
    report.agents.length > 0 && report.agents.every(isCustomAgentType)
  if ((customOnly || hasMultipleForSource) && report.agents.length === 1) {
    return getAgentLabel(report.agents[0])
  }
  return SOURCE_NAME[report.source]
}

/** An extension's report as the extensions store lists it: the extension,
 *  and its source's declaration (`null` if the extension no longer
 *  declares it). */
export interface ExtensionReportSource {
  extension: ExtensionContributions
  declaration: UsageSourceContribution | null
}

/** The contributions snapshot with its phase-two declarations
 *  (`ExtensionContributions.mounts`, until `types.gen.ts` has it). */
type ContributionsWithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

/**
 * The resolver of an extension's report to its extension and source, while
 * extensions are on and the store lists it; `null` for every other report.
 */
export function useExtensionReportSource(): (
  report: UsageReport
) => ExtensionReportSource | null {
  const extensions = useEnabledExtensions()
  return useCallback(
    (report: UsageReport) => {
      const origin = report.extension
      if (report.source !== "extension" || !origin || !extensions) return null
      const extension = extensions.get(origin.instance)
      if (!extension) return null
      const declaration =
        (extension as ContributionsWithMounts).mounts?.usageSources?.find(
          (source) => source.id === origin.source
        ) ?? null
      return { extension, declaration }
    },
    [extensions]
  )
}

/**
 * The resolver of a report's name: {@link reportTitle}, but an extension's
 * source by its title in the current language (the store's), else the
 * English title the backend sent. Extension text: render as text only.
 */
export function useReportTitle(): (
  report: UsageReport,
  allReports?: readonly UsageReport[]
) => string {
  const sourceOf = useExtensionReportSource()
  const text = useExtensionText()
  const t = useTranslations("extensions.B7")
  return useCallback(
    (report: UsageReport, allReports?: readonly UsageReport[]) => {
      if (report.source !== "extension") return reportTitle(report, allReports)
      const declared = sourceOf(report)?.declaration
      return (
        (declared ? text(declared.title).trim() : "") ||
        report.provider_name?.trim() ||
        t("unnamedSource")
      )
    },
    [sourceOf, text, t]
  )
}

/** A report's icon: its agent's; an extension's source's own (a puzzle
 *  piece when it has none or the store does not list it); else a wallet,
 *  for a provider. */
export function UsageReportIcon({
  report,
  className,
}: {
  report: UsageReport
  className?: string
}) {
  const sourceOf = useExtensionReportSource()
  const agent = reportIconAgent(report)
  if (agent) {
    return <AgentIcon agentType={agent} className={cn("shrink-0", className)} />
  }
  const muted = cn("shrink-0 text-muted-foreground", className)
  if (report.source === "extension") {
    const origin = sourceOf(report)
    return origin ? (
      <ExtensionIcon
        icon={origin.declaration?.icon}
        extension={origin.extension}
        fallback={Puzzle}
        className={muted}
      />
    ) : (
      <Puzzle aria-hidden="true" className={muted} />
    )
  }
  return <Wallet className={muted} />
}

/** Session figures fresher than this mark the card "live". */
const LIVE_FOR_MS = 15 * 60_000

export const TONE_TEXT: Record<UsageTone, string> = {
  ok: "text-foreground",
  warn: "text-amber-600 dark:text-amber-400",
  danger: "text-destructive",
}

export const TONE_BAR: Record<UsageTone, string> = {
  ok: "bg-primary",
  warn: "bg-amber-500",
  danger: "bg-destructive",
}

/** A window's name: its period, then what it is about. */
export function useWindowLabel() {
  const t = useTranslations("UsageLimits")
  return (window: UsageWindow) => {
    let base: string
    if (window.id === "monthly_spend") base = t("window.monthlySpend")
    else if (window.kind === "session")
      base =
        window.duration_mins === 300
          ? t("window.session")
          : t("window.interval")
    else if (window.kind === "weekly") base = t("window.weekly")
    else if (window.kind === "monthly") base = t("window.monthly")
    else base = window.label
    return window.scope_label ? `${base} · ${window.scope_label}` : base
  }
}

export function useResetText() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  return (resetsAt: string | null, now: number) => {
    if (!resetsAt) return null
    const phrase = resetPhrase(resetsAt, now, locale)
    if (!phrase) return null
    if (phrase.kind === "at") return t("resetAt", { time: phrase.text })
    if (phrase.hours === 0 && phrase.minutes === 0) return t("resetSoon")
    return phrase.hours > 0
      ? t("resetInHours", { hours: phrase.hours, minutes: phrase.minutes })
      : t("resetInMinutes", { minutes: phrase.minutes })
  }
}

export function WindowBar({
  window,
  readout,
  now,
  meta,
}: {
  window: UsageWindow
  readout: LimitsReadout
  now: number
  /** Replaces the reset time (a spend window shows its money instead). */
  meta?: string | null
}) {
  const t = useTranslations("UsageLimits")
  const label = useWindowLabel()
  const resetText = useResetText()
  const tone = usageTone(window.used_percent)
  const pct = shownPercent(window.used_percent, readout)
  const trailing = meta ?? resetText(window.resets_at, now)
  return (
    <div data-testid="usage-window">
      <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-0.5 text-xs">
        <span className="min-w-0 break-words text-muted-foreground">
          {label(window)}
        </span>
        <span className="ms-auto shrink-0 tabular-nums text-muted-foreground">
          <span className={cn("font-medium", TONE_TEXT[tone])}>
            {t(readout === "used" ? "percentUsed" : "percentLeft", { pct })}
          </span>
          {trailing ? <span> · {trailing}</span> : null}
        </span>
      </div>
      <div
        className="mt-1.5 h-1.5 overflow-hidden rounded-full bg-muted"
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct}
        aria-label={label(window)}
      >
        <div
          className={cn(
            "h-full rounded-full transition-[width]",
            TONE_BAR[tone]
          )}
          style={{ width: `${pct}%` }}
        />
      </div>
    </div>
  )
}

function money(balance: UsageBalance, amount: number, locale: string) {
  return balance.unit.kind === "currency"
    ? formatMoney(amount, balance.unit.code, locale)
    : new Intl.NumberFormat(locale, { maximumFractionDigits: 2 }).format(amount)
}

/** One line for a report's money, where a popover has room for no more:
 *  what is left, else what was spent this month, else the first other. */
export function useHeadlineBalance() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  return (figures: UsageFigures): string | null => {
    const balances = figures.balances
    const left = balances.find(
      (b) => b.id.startsWith("balance:") && b.remaining != null
    )
    if (left?.remaining != null) return money(left, left.remaining, locale)
    const month = balances.find((b) => b.id === "spend_monthly")
    if (month?.used != null)
      return `${t("spendMonth")} ${money(month, month.used, locale)}`
    for (const balance of balances) {
      const amount = balance.remaining ?? balance.used
      if (amount == null) continue
      const label =
        balance.id === "extra_usage"
          ? t("extraUsage")
          : balance.id === "credits"
            ? t("credits")
            : balance.label
      return `${label} ${money(balance, amount, locale)}`
    }
    return null
  }
}

function Balances({ figures }: { figures: UsageFigures }) {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const balances = figures.balances
  if (balances.length === 0) return null
  const byId = (id: string) => balances.find((b) => b.id === id)
  const rows: React.ReactNode[] = []

  // DeepSeek: what is left, per currency, and how it splits.
  for (const balance of balances.filter((b) => b.id.startsWith("balance:"))) {
    if (balance.remaining == null) continue
    rows.push(
      <div key={balance.id}>
        <div className="flex items-baseline gap-2">
          <span className="text-xl font-semibold tabular-nums">
            {money(balance, balance.remaining, locale)}
          </span>
          <span className="text-xs text-muted-foreground">{t("balance")}</span>
        </div>
        {balance.topped_up != null || balance.granted != null ? (
          <div className="mt-0.5 flex gap-3 text-xs text-muted-foreground tabular-nums">
            {balance.topped_up != null ? (
              <span>
                {t("toppedUp")}{" "}
                <b className="font-medium text-foreground">
                  {money(balance, balance.topped_up, locale)}
                </b>
              </span>
            ) : null}
            {balance.granted != null ? (
              <span>
                {t("granted")}{" "}
                <b className="font-medium text-foreground">
                  {money(balance, balance.granted, locale)}
                </b>
              </span>
            ) : null}
          </div>
        ) : null}
      </div>
    )
  }

  // OpenRouter: what the key spent.
  const month = byId("spend_monthly")
  const day = byId("spend_daily")
  const week = byId("spend_weekly")
  if (month?.used != null || day?.used != null || week?.used != null) {
    rows.push(
      <div key="spend">
        {month?.used != null ? (
          <div className="flex items-baseline gap-2">
            <span className="text-xl font-semibold tabular-nums">
              {money(month, month.used, locale)}
            </span>
            <span className="text-xs text-muted-foreground">
              {t("spendMonth")}
            </span>
          </div>
        ) : null}
        <div className="mt-0.5 flex gap-3 text-xs text-muted-foreground tabular-nums">
          {day?.used != null ? (
            <span>
              {t("spendToday")}{" "}
              <b className="font-medium text-foreground">
                {money(day, day.used, locale)}
              </b>
            </span>
          ) : null}
          {week?.used != null ? (
            <span>
              {t("spendWeek")}{" "}
              <b className="font-medium text-foreground">
                {money(week, week.used, locale)}
              </b>
            </span>
          ) : null}
        </div>
      </div>
    )
  }

  // Claude extra usage and Codex credits: one line each.
  for (const balance of balances) {
    if (balance.id.startsWith("balance:") || balance.id.startsWith("spend_"))
      continue
    const label =
      balance.id === "extra_usage"
        ? t("extraUsage")
        : balance.id === "credits"
          ? t("credits")
          : balance.label
    const value =
      balance.used != null && balance.limit != null
        ? `${money(balance, balance.used, locale)} / ${money(balance, balance.limit, locale)}`
        : balance.remaining != null
          ? money(balance, balance.remaining, locale)
          : balance.used != null
            ? money(balance, balance.used, locale)
            : null
    if (!value) continue
    rows.push(
      <div
        key={balance.id}
        className="flex items-baseline justify-between gap-2 text-xs"
      >
        <span className="text-muted-foreground">{label}</span>
        <span className="font-medium tabular-nums">{value}</span>
      </div>
    )
  }
  return rows.length ? <div className="space-y-2">{rows}</div> : null
}

export function useProblemText() {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  return (problem: UsageProblem, now: number) => {
    switch (problem.kind) {
      case "not_signed_in":
        return t("problem.notSignedIn")
      case "expired":
        return t("problem.expired", {
          agent: getAgentLabel(problem.refreshed_by),
        })
      case "rejected":
        return t("problem.rejected", { status: problem.status })
      case "rate_limited": {
        const at = Date.parse(problem.until)
        const time = Number.isNaN(at)
          ? ""
          : new Date(at).toLocaleTimeString(locale, {
              hour: "2-digit",
              minute: "2-digit",
            })
        return at > now
          ? t("problem.rateLimited", { time })
          : t("problem.rateLimitedOver")
      }
      case "no_subscription":
        return problem.message
          ? t("problem.noSubscriptionWith", { message: problem.message })
          : t("problem.noSubscription")
      case "outdated":
        return t("problem.outdated", { version: problem.min_version })
      case "failed":
        return t("problem.failed", { message: problem.message })
    }
  }
}

export function UsageLimitCard({
  report,
  allReports,
  readout,
  now,
  onRefresh,
}: {
  report: UsageReport
  allReports?: readonly UsageReport[]
  readout: LimitsReadout
  now: number
  onRefresh: (id: string) => void
}) {
  const t = useTranslations("UsageLimits")
  const tExt = useTranslations("extensions.B7")
  const locale = useLocale()
  const problemText = useProblemText()
  useSyncExternalStore(
    subscribeCustomAgentDisplay,
    getCustomAgentDisplayVersion,
    getCustomAgentDisplayVersion
  )
  const titleOf = useReportTitle()
  const sourceOf = useExtensionReportSource()
  const extensionName = useExtensionName()
  const figures = figuresOf(report.state)
  const stale = report.state.kind === "unavailable" && figures !== null
  const iconAgent = reportIconAgent(report)
  const fromExtension = report.source === "extension"
  const isProvider = !iconAgent && !fromExtension
  const title = titleOf(report, allReports)
  const origin = fromExtension ? sourceOf(report) : null
  const live =
    report.live_at !== null && now - Date.parse(report.live_at) < LIVE_FOR_MS
  const soleAgentMatchesTitle =
    !isProvider &&
    report.agents.length === 1 &&
    (getAgentLabel(report.agents[0]) === title ||
      report.agents[0] === iconAgent)
  const agentNames = soleAgentMatchesTitle
    ? ""
    : report.agents.map(getAgentLabel).join(t("agentSeparator"))
  const checkedAt = report.live_at ?? report.succeeded_at ?? report.checked_at
  const windows = figures ? orderWindows(figures.windows) : []
  const extra = figures?.balances.find((b) => b.id === "extra_usage")

  let note: { text: string; tone: "amber" | "gray" } | null = null
  if (report.state.kind === "unavailable") {
    const base = problemText(report.state.problem, now)
    const lastAt = report.succeeded_at ?? report.live_at
    note = {
      text:
        stale && lastAt
          ? `${base} ${t("staleSince", { ago: timeAgo(lastAt, now, locale) })}`
          : base,
      tone:
        report.state.problem.kind === "failed" ||
        report.state.problem.kind === "rate_limited"
          ? "gray"
          : "amber",
    }
  } else if (report.state.kind === "not_fetched") {
    note = {
      text: report.fetching
        ? t("fetching")
        : report.refresh === "manual"
          ? t("notFetchedManual")
          : t("notFetched"),
      tone: "gray",
    }
  }

  return (
    <article
      data-testid="usage-limit-card"
      className="flex flex-col gap-3 rounded-xl border border-border bg-card p-4"
    >
      <header className="flex items-start gap-3">
        <span className="flex size-9 shrink-0 items-center justify-center">
          <UsageReportIcon
            report={report}
            className={iconAgent ? "size-7" : "size-6"}
          />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5">
            <h3 className="text-[0.8125rem] font-semibold">{title}</h3>
            {isProvider ? <Badge>{t("badgeProvider")}</Badge> : null}
            {origin ? (
              <Badge className="max-w-full min-w-0">
                <span className="truncate">
                  {tExt("fromExtension", {
                    name: extensionName(origin.extension),
                  })}
                </span>
              </Badge>
            ) : null}
            {report.plan_label ? <Badge>{report.plan_label}</Badge> : null}
            {live ? (
              <Badge className="text-emerald-700 dark:text-emerald-400">
                <span className="size-1.5 rounded-full bg-current" />
                {t("badgeLive")}
              </Badge>
            ) : null}
            {report.refresh === "manual" ? (
              <Badge>{t("badgeManual")}</Badge>
            ) : null}
          </div>
          <p className="mt-0.5 truncate text-xs text-muted-foreground">
            {[
              report.account_label ? maskAccount(report.account_label) : null,
              agentNames
                ? t(isProvider ? "boundBy" : "usedBy", { agents: agentNames })
                : null,
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {checkedAt ? (
            <span className="text-[0.6875rem] text-muted-foreground">
              {timeAgo(checkedAt, now, locale)}
            </span>
          ) : null}
          <Button
            type="button"
            size="icon"
            variant="ghost"
            className="size-7 text-muted-foreground"
            disabled={report.fetching}
            onClick={() => onRefresh(report.id)}
            title={
              report.refresh === "manual"
                ? t("refreshManual")
                : report.refresh === "on_activity"
                  ? t("refreshOnActivity")
                  : t("refresh")
            }
            aria-label={
              report.refresh === "manual" ? t("refreshManual") : t("refresh")
            }
          >
            <RefreshCw
              className={cn("size-3.5", report.fetching && "animate-spin")}
            />
          </Button>
        </div>
      </header>

      {note ? (
        <p
          role="status"
          className={cn(
            "rounded-md px-2.5 py-1.5 text-xs leading-relaxed",
            note.tone === "amber"
              ? "bg-amber-500/10 text-amber-800 dark:text-amber-300"
              : "bg-muted text-muted-foreground"
          )}
        >
          {note.text}
        </p>
      ) : null}

      {windows.length > 0 ? (
        <div className={cn("space-y-3", stale && "opacity-60")}>
          {windows.map((window) => (
            <WindowBar
              key={window.id}
              window={window}
              readout={readout}
              now={now}
              meta={
                window.id === "monthly_spend" &&
                extra?.used != null &&
                extra.limit != null &&
                extra.unit.kind === "currency"
                  ? `${formatMoney(extra.used, extra.unit.code, locale)} / ${formatMoney(extra.limit, extra.unit.code, locale)}`
                  : undefined
              }
            />
          ))}
        </div>
      ) : null}

      {figures ? (
        <div className={cn(stale && "opacity-60")}>
          <Balances
            figures={
              // The spend window already says what extra usage cost.
              windows.some((w) => w.id === "monthly_spend")
                ? {
                    ...figures,
                    balances: figures.balances.filter(
                      (b) => b.id !== "extra_usage"
                    ),
                  }
                : figures
            }
          />
        </div>
      ) : null}

      {figures?.reset_credits ? (
        <p className="text-xs text-muted-foreground">
          {t("resetCredits", { count: figures.reset_credits })}
        </p>
      ) : null}
    </article>
  )
}

function Badge({
  children,
  className,
}: {
  children: React.ReactNode
  className?: string
}) {
  return (
    <span
      className={cn(
        "inline-flex h-4.5 items-center gap-1 rounded-full bg-muted px-1.5 text-[0.6875rem] font-medium text-muted-foreground",
        className
      )}
    >
      {children}
    </span>
  )
}
