import { formatTimeAgo } from "@/lib/relative-time"
import type {
  AgentType,
  UsageFigures,
  UsageReport,
  UsageState,
  UsageWindow,
} from "@/lib/types"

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

/** The most strained window's used share, or -1 without windows. */
export function maxUsed(report: UsageReport): number {
  const figures = figuresOf(report.state)
  if (!figures || figures.windows.length === 0) return -1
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

/** A read account's most strained window; `null` when it has balances
 *  only (credits, money left), which the bar shows instead. */
export interface HeadlineWindow {
  report: UsageReport
  window: UsageWindow | null
}

/**
 * The status bar's accounts: each read one with its most strained window, in
 * the order the reports come in. Kept figures of a failed read are left out —
 * the bar shows what holds now, the bubble says what failed.
 */
export function headlineWindows(
  reports: readonly UsageReport[]
): HeadlineWindow[] {
  const picks: HeadlineWindow[] = []
  for (const report of reports) {
    if (report.state.kind !== "available") continue
    let top: UsageWindow | null = null
    for (const window of report.state.windows) {
      if (!top || window.used_percent > top.used_percent) top = window
    }
    picks.push({ report, window: top })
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

/** Windows in a stable order: by period, then as reported. */
export function orderWindows(windows: readonly UsageWindow[]): UsageWindow[] {
  const order = { session: 0, weekly: 1, monthly: 2, other: 3 } as const
  return windows
    .map((window, index) => ({ window, index }))
    .sort(
      (a, b) => order[a.window.kind] - order[b.window.kind] || a.index - b.index
    )
    .map(({ window }) => window)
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
