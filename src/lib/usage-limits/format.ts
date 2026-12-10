import { getAgentLabel } from "@/lib/custom-agents"
import { formatTimeAgo } from "@/lib/relative-time"
import {
  isCustomAgentType,
  type AgentType,
  type UsageFigures,
  type UsageReport,
  type UsageState,
  type UsageWindow,
} from "@/lib/types"
import type { StatusBarHeadlineMode } from "./view-prefs"

/** Agents that serve many vendors' models (OpenCode, Pi): the account their
 *  report reads is one they may use, not the one a given conversation
 *  draws on, which depends on the model picked. */
const MANY_VENDOR_AGENTS: ReadonlySet<AgentType> = new Set(["open_code", "pi"])

/** Whether `agent`'s report is the account each of its turns draws on. */
export function turnsDrawOnReport(agent: AgentType): boolean {
  return !MANY_VENDOR_AGENTS.has(agent)
}

/** The figures on show: current, or kept from the last success. */
export function figuresOf(state: UsageState): UsageFigures | null {
  if (state.kind === "available") return state
  if (state.kind === "unavailable") return state.last
  return null
}

/** Whether `window` is a plan quota window (excludes extra pay-as-you-go spend
 *  and surface-only counters). */
export function isQuotaWindow(window: UsageWindow): boolean {
  return (
    window.id !== "monthly_spend" && !window.id.startsWith("weekly_surface:")
  )
}

/** Whether `window` applies across the whole account rather than to one
 *  model/group sub-limit, surface, or extra spend cap. */
export function isPrimaryAccountWindow(window: UsageWindow): boolean {
  return (
    isQuotaWindow(window) &&
    window.model_scope.length === 0 &&
    !window.scope_label
  )
}

/** Pick the headline window for a report according to `mode`:
 *  - `"primary"` (default): the most strained primary account-wide window when
 *    any exist (so a single-model cap such as `Weekly · Fable` at 100% never
 *    claims the whole account is full), falling back to scoped group windows
 *    (e.g. Antigravity's model groups) when no unscoped window exists.
 *  - `"highest"`: the single highest quota window across all limits, including
 *    model-specific sub-limits.
 *  - `"session"` / `"weekly"`: prefer matching primary windows of that period,
 *    then scoped quota windows of that period, falling back to `"primary"`. */
export function pickHeadlineWindow(
  windows: readonly UsageWindow[],
  mode: StatusBarHeadlineMode = "primary"
): {
  window: UsageWindow | null
  exhaustedScoped: UsageWindow[]
} {
  const ordered = orderWindows(windows)
  const primary = ordered.filter(isPrimaryAccountWindow)
  const quota = ordered.filter(isQuotaWindow)
  const fallbackPool =
    primary.length > 0 ? primary : quota.length > 0 ? quota : ordered
  let pool: UsageWindow[]
  if (mode === "highest") {
    pool = quota.length > 0 ? quota : ordered
  } else if (mode === "session" || mode === "weekly") {
    const primaryKind = primary.filter((w) => w.kind === mode)
    const quotaKind = quota.filter((w) => w.kind === mode)
    pool =
      primaryKind.length > 0
        ? primaryKind
        : quotaKind.length > 0
          ? quotaKind
          : fallbackPool
  } else {
    pool = fallbackPool
  }
  let top: UsageWindow | null = null
  for (const window of pool) {
    if (!top || window.used_percent > top.used_percent) top = window
  }
  const exhaustedScoped =
    mode !== "highest" && primary.length > 0
      ? quota.filter(
          (w) =>
            !isPrimaryAccountWindow(w) &&
            w.used_percent >= 100 &&
            w.id !== top?.id
        )
      : []
  return { window: top, exhaustedScoped }
}

/** The most strained headline window's used share, or -1 without windows. */
export function maxUsed(report: UsageReport): number {
  const figures = figuresOf(report.state)
  if (!figures || figures.windows.length === 0) return -1
  const { window } = pickHeadlineWindow(figures.windows)
  if (window) return window.used_percent
  return Math.max(...figures.windows.map((w) => w.used_percent))
}

/**
 * Cards in reading order: reports with current figures first, the most
 * strained window first; then the ones not read yet; failures last (paseo,
 * prototype ⑤).
 */
export function sortReports(reports: readonly UsageReport[]): UsageReport[] {
  const rank = (report: UsageReport) =>
    report.state.kind === "available"
      ? 0
      : report.state.kind === "not_fetched"
        ? 1
        : 2
  return [...reports].sort(
    (a, b) =>
      rank(a) - rank(b) || maxUsed(b) - maxUsed(a) || a.id.localeCompare(b.id)
  )
}

/**
 * Reports in the agents' own order, the one the new-conversation page's agent
 * list keeps (`order`: every agent type, as `useAcpAgents` lists them). A
 * report sits where the first agent drawing on it sits; one no agent lists
 * yet sits where its vendor's agent (`ownAgent`) does. Ties, and reports of
 * no listed agent (last), keep a stable order by id.
 */
export function reportsInAgentOrder(
  reports: readonly UsageReport[],
  order: readonly AgentType[],
  ownAgent: (report: UsageReport) => AgentType | null
): UsageReport[] {
  const index = new Map(order.map((agent, i) => [agent, i]))
  const rank = (report: UsageReport) => {
    const own = report.agents.length > 0 ? null : ownAgent(report)
    const agents = own ? [own] : report.agents
    return Math.min(
      order.length,
      ...agents.map((a) => index.get(a) ?? Infinity)
    )
  }
  return [...reports].sort(
    (a, b) => rank(a) - rank(b) || a.id.localeCompare(b.id)
  )
}

/** A read account's headline window; `null` when it has balances only
 *  (credits, money left), which the bar shows instead. */
export interface HeadlineWindow {
  report: UsageReport
  window: UsageWindow | null
  /** Model-scoped sub-limits already at 100% while an account-wide primary
   *  window still has headroom. */
  exhaustedScoped: UsageWindow[]
}

/**
 * The status bar's accounts: each read one with its primary headline window, in
 * the order the reports come in. Kept figures of a failed read are left out —
 * the bar shows what holds now, the bubble says what failed.
 */
export function headlineWindows(
  reports: readonly UsageReport[],
  mode: StatusBarHeadlineMode = "primary"
): HeadlineWindow[] {
  const picks: HeadlineWindow[] = []
  for (const report of reports) {
    if (report.state.kind !== "available") continue
    const { window, exhaustedScoped } = pickHeadlineWindow(
      report.state.windows,
      mode
    )
    picks.push({ report, window, exhaustedScoped })
  }
  return picks
}

export type UsageTone = "ok" | "warn" | "danger"

/** Coloured by what is used, whichever way it is read: ≥70% amber, ≥90%
 *  red (paseo's thresholds). */
export function usageTone(usedPercent: number): UsageTone {
  if (usedPercent >= 90) return "danger"
  if (usedPercent >= 70) return "warn"
  return "ok"
}

/** The share to print, as used or as left. */
export function shownPercent(
  usedPercent: number,
  readout: "used" | "left"
): number {
  const value = readout === "used" ? usedPercent : 100 - usedPercent
  return Math.round(Math.min(100, Math.max(0, value)))
}

/** Windows in a stable order: by period, unscoped account-wide windows before
 *  scoped sub-limits of the same period, then as reported. */
export function orderWindows(windows: readonly UsageWindow[]): UsageWindow[] {
  const order = { session: 0, weekly: 1, monthly: 2, other: 3 } as const
  const scopeRank = (window: UsageWindow) =>
    isPrimaryAccountWindow(window) ? 0 : 1
  return windows
    .map((window, index) => ({ window, index }))
    .sort(
      (a, b) =>
        order[a.window.kind] - order[b.window.kind] ||
        scopeRank(a.window) - scopeRank(b.window) ||
        a.index - b.index
    )
    .map(({ window }) => window)
}

/** Windows to show for one account inside compact popovers: account-wide
 *  primary windows first in period order, then scoped windows (most strained
 *  first), up to `limit` total. */
export function popoverWindows(
  windows: readonly UsageWindow[],
  limit = 4
): UsageWindow[] {
  const ordered = orderWindows(windows)
  const primary = ordered.filter(isPrimaryAccountWindow)
  if (primary.length === 0) {
    return ordered.slice(0, limit)
  }
  const scopedQuota = ordered
    .filter((w) => !isPrimaryAccountWindow(w) && isQuotaWindow(w))
    .sort((a, b) => b.used_percent - a.used_percent)
  const extra = ordered
    .filter((w) => !isQuotaWindow(w))
    .sort((a, b) => b.used_percent - a.used_percent)
  return [...primary, ...scopedQuota, ...extra].slice(0, limit)
}

const COMPACT_PREFIXES = [
  "Claude Code",
  "Claude",
  "Codex CLI",
  "Codex",
  "Google Antigravity",
  "Antigravity",
  "Gemini CLI",
  "Gemini",
  "Kimi Code",
  "OpenCode Go",
  "OpenCode",
  "Grok",
  "Cursor",
  "Pi",
]

/** Compact disambiguator for the status bar when several reports share a
 *  vendor (`"Claude Code 3"` -> `"#3"`, `"Claude Work"` -> `"Work"`). `null`
 *  when only one report uses that vendor or when the report is the built-in
 *  default seat alongside custom siblings. */
export function compactAccountBadge(
  report: UsageReport,
  sameSourceCount: number
): string | null {
  if (sameSourceCount <= 1 || report.agents.length === 0) return null
  const primaryAgent = report.agents[0]
  if (!isCustomAgentType(primaryAgent)) return null
  const label = getAgentLabel(primaryAgent).trim()
  if (!label) return null
  let short = label
  for (const prefix of COMPACT_PREFIXES) {
    if (short.toLowerCase().startsWith(prefix.toLowerCase())) {
      const remainder = short.slice(prefix.length).replace(/^[\s·\-–:#/]+/, "")
      if (remainder) {
        short = remainder
      }
      break
    }
  }
  if (/^\d+$/.test(short)) {
    short = `#${short}`
  }
  return short.length > 8 ? `${short.slice(0, 7)}…` : short
}

const SCOPE_LABEL_STOPWORDS = new Set(["and", "or", "the", "for", "models"])

/** Whether a model id (e.g. `claude-fable-5-2` or `gemini-2.5-pro`) matches a
 *  window's normalized `model_scope` tokens, or its `scope_label` tokens when
 *  `model_scope` is empty (e.g. Antigravity's `"Gemini"` / `"Claude and GPT"`). */
export function modelMatchesWindowScope(
  modelId: string | null | undefined,
  window: UsageWindow
): boolean {
  if (!modelId) return false
  const scopes =
    window.model_scope.length > 0
      ? window.model_scope
      : window.scope_label
        ? window.scope_label
            .toLowerCase()
            .split(/[^a-z0-9]+/)
            .filter((t) => t.length >= 3 && !SCOPE_LABEL_STOPWORDS.has(t))
        : []
  if (scopes.length === 0) return false
  const normalized = modelId.toLowerCase().replace(/[^a-z0-9]+/g, "_")
  const tokens = normalized.split("_").filter(Boolean)
  return scopes.some(
    (scope) =>
      normalized.includes(scope.toLowerCase()) ||
      tokens.includes(scope.toLowerCase())
  )
}

export function formatMoney(
  amount: number,
  currency: string,
  locale: string
): string {
  try {
    return new Intl.NumberFormat(locale, {
      style: "currency",
      currency,
      maximumFractionDigits: 2,
    }).format(amount)
  } catch {
    return `${amount.toFixed(2)} ${currency}`
  }
}

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR

export type ResetPhrase =
  | { kind: "in"; hours: number; minutes: number }
  | { kind: "at"; text: string }

/**
 * When a window resets, as a reader wants it: "in 1 h 48 min" within a day,
 * the weekday and time within six days, the date and time within a week, else
 * the date. Six, not seven: from six days on the weekday is today's again, and
 * "Tue 21:32" on a Tuesday reads as today — already past.
 */
export function resetPhrase(
  resetsAt: string,
  now: number,
  locale: string
): ResetPhrase | null {
  const at = Date.parse(resetsAt)
  if (Number.isNaN(at)) return null
  const left = at - now
  if (left <= 0) return { kind: "in", hours: 0, minutes: 0 }
  if (left < DAY) {
    const total = Math.ceil(left / MINUTE)
    return {
      kind: "in",
      hours: Math.floor(total / 60),
      minutes: total % 60,
    }
  }
  const date = new Date(at)
  const text =
    left < 6 * DAY
      ? date.toLocaleString(locale, {
          weekday: "short",
          hour: "2-digit",
          minute: "2-digit",
        })
      : left < 7 * DAY
        ? date.toLocaleString(locale, {
            month: "numeric",
            day: "numeric",
            hour: "2-digit",
            minute: "2-digit",
          })
        : date.toLocaleDateString(locale, { month: "numeric", day: "numeric" })
  return { kind: "at", text }
}

/**
 * How long until `report` may be read again, in ms (0 when it may now): the
 * minimum interval after its last read, or a wait the endpoint asked for. A
 * refresh pressed before then is skipped by the backend.
 */
export function refreshWait(report: UsageReport, now: number): number {
  const until = [report.next_read_at, report.retry_at]
    .map((at) => (at ? Date.parse(at) : NaN))
    .filter((at) => !Number.isNaN(at))
  return Math.max(0, ...until.map((at) => at - now))
}

/** Wall-clock time of a reset, with the day when it is not today. */
export function resetClock(resetsAt: number, now: number, locale: string) {
  const date = new Date(resetsAt)
  const sameDay = new Date(now).toDateString() === date.toDateString()
  return sameDay
    ? date.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleString(locale, {
        month: "numeric",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      })
}

/** "3 min ago" for an ISO time, in `locale`. */
export function timeAgo(iso: string, now: number, locale: string): string {
  const at = Date.parse(iso)
  return Number.isNaN(at) ? "" : formatTimeAgo(at, now, locale)
}

/** Mask the middle of an e-mail's local part: `a•••@example.com`. */
export function maskAccount(label: string): string {
  const at = label.indexOf("@")
  if (at <= 1) return label
  return `${label[0]}•••${label.slice(at)}`
}
