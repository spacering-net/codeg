import type { AgentType, UsageLimitsSnapshot, UsageWindow } from "@/lib/types"
import { figuresOf, turnsDrawOnReport } from "./format"

/**
 * When a turn that hit a usage limit can run again (plan §8), from the most
 * reliable source there is:
 *
 *   1. the failure's own words — Claude Code's limit line, Codex's "try
 *      again at";
 *   2. the limits cache: a window of this agent's account that is spent and
 *      resets later. A Claude session's own rate-limit figures, the failed
 *      prompt's included, are merged into the cache as they arrive, so this
 *      is that window's reset when the session named one;
 *   3. otherwise nothing.
 */
export interface LimitReset {
  /** Epoch ms. */
  resetsAt: number
  /** Which window, when known. */
  window?: "session" | "weekly"
}

// Claude Code's own limit line (orca `claude-limit-line.ts`): older builds'
// "Claude AI usage limit reached|<epoch s>", and "You've hit your session
// limit · resets 3pm (America/New_York)", whose reset is "3pm" or "3:30pm"
// within a day, else "Nov 20, 3pm" (a year when not this one).
const CLAUDE_LEGACY = /^Claude AI usage limit reached\|(\d{9,11})\s*$/i
const CLAUDE_HIT = /^You(?:'|’)ve hit your (?:[\w-]+ )*limit\b/i
const CLAUDE_RESET =
  /\bresets (?:([A-Z][a-z]{2}) (\d{1,2}), (?:(\d{4}), )?)?(\d{1,2})(?::(\d{2}))? ?(am|pm)\b(?: \(([^)]+)\))?/i
// Codex (t3code `codexUsageLimits.ts`): "Try again at 3:37 PM." for today,
// else "try again at Nov 11th, 2026 3:37 PM.", in Codex's local time.
const CODEX_RESET =
  /[Tt]ry again at (?:([A-Z][a-z]{2}) (\d{1,2})(?:st|nd|rd|th), (\d{4}) )?(\d{1,2}):(\d{2}) ([AP]M)\./
const MONTHS = [
  "jan",
  "feb",
  "mar",
  "apr",
  "may",
  "jun",
  "jul",
  "aug",
  "sep",
  "oct",
  "nov",
  "dec",
]
const DAY_MS = 24 * 60 * 60 * 1000

/** Words that mark a failure as a usage limit when no category says so. */
const LIMIT_WORDS = /usage limit|rate limit|hit your .*limit|quota/i

export function looksLikeLimit(message: string): boolean {
  return LIMIT_WORDS.test(message) || CLAUDE_LEGACY.test(message.trim())
}

interface WallClock {
  year: number
  month: number
  day: number
  hour: number
  minute: number
}

/** The wall clock in `zone` (undefined: this machine's) at `epoch`. */
function zonedDate(epoch: number, zone?: string): WallClock | undefined {
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: zone,
      hourCycle: "h23",
      year: "numeric",
      month: "numeric",
      day: "numeric",
      hour: "numeric",
      minute: "numeric",
    }).formatToParts(epoch)
    const part = (type: string) =>
      Number(parts.find((entry) => entry.type === type)?.value)
    return {
      year: part("year"),
      month: part("month") - 1,
      day: part("day"),
      hour: part("hour"),
      minute: part("minute"),
    }
  } catch {
    return undefined
  }
}

/** The epoch whose wall clock in `zone` is `clock`. */
function zonedEpoch(clock: WallClock, zone?: string): number | undefined {
  const target = Date.UTC(
    clock.year,
    clock.month,
    clock.day,
    clock.hour,
    clock.minute
  )
  let epoch = target
  for (let pass = 0; pass < 2; pass += 1) {
    const seen = zonedDate(epoch, zone)
    if (!seen) return undefined
    epoch +=
      target - Date.UTC(seen.year, seen.month, seen.day, seen.hour, seen.minute)
  }
  return epoch
}

function nextDay(clock: WallClock): WallClock {
  const next = new Date(Date.UTC(clock.year, clock.month, clock.day) + DAY_MS)
  return {
    ...clock,
    year: next.getUTCFullYear(),
    month: next.getUTCMonth(),
    day: next.getUTCDate(),
  }
}

/** Claude Code's limit line, read at `now`. */
export function claudeLimitReset(
  message: string,
  now: number
): LimitReset | null {
  const text = message.trim()
  const legacy = CLAUDE_LEGACY.exec(text)?.[1]
  if (legacy) {
    const at = Number(legacy) * 1000
    return at > now ? { resetsAt: at } : null
  }
  const hit = CLAUDE_HIT.exec(text)?.[0].toLowerCase()
  if (!hit) return null
  const window = / session /.test(hit)
    ? "session"
    : / weekly /.test(hit)
      ? "weekly"
      : undefined
  const match = CLAUDE_RESET.exec(text)
  if (!match) return null
  const [, monthName, dayText, yearText, hourText, minuteText, meridiem, zone] =
    match
  const hour =
    (Number(hourText) % 12) + (meridiem?.toLowerCase() === "pm" ? 12 : 0)
  const minute = minuteText ? Number(minuteText) : 0
  if (hour > 23 || minute > 59) return null
  const today = zonedDate(now, zone)
  if (!today) return null
  let at: number | undefined
  if (!monthName) {
    // A time alone: its next occurrence.
    at = zonedEpoch({ ...today, hour, minute }, zone)
    if (at !== undefined && at <= now) {
      at = zonedEpoch(nextDay({ ...today, hour, minute }), zone)
    }
  } else {
    const month = MONTHS.indexOf(monthName.toLowerCase())
    if (month === -1) return null
    const year = yearText ? Number(yearText) : today.year
    at = zonedEpoch({ year, month, day: Number(dayText), hour, minute }, zone)
  }
  if (at === undefined || at <= now) return null
  return window ? { resetsAt: at, window } : { resetsAt: at }
}

/** Codex's "try again at", in this machine's zone, read at `now`. Codex
 *  drops the seconds, so the minute after is the first one past the reset. */
export function codexLimitReset(
  message: string,
  now: number
): LimitReset | null {
  const match = CODEX_RESET.exec(message)
  if (!match) return null
  const [, monthName, dayText, yearText, hourText, minuteText, meridiem] = match
  const hour = (Number(hourText) % 12) + (meridiem === "PM" ? 12 : 0)
  const minute = Number(minuteText)
  const today = new Date(now)
  let date: Date
  if (monthName === undefined) {
    date = new Date(
      today.getFullYear(),
      today.getMonth(),
      today.getDate(),
      hour,
      minute
    )
  } else {
    const month = MONTHS.indexOf(monthName.toLowerCase())
    if (month === -1) return null
    date = new Date(Number(yearText), month, Number(dayText), hour, minute)
  }
  const at = date.getTime() + 60_000
  return at > now ? { resetsAt: at } : null
}

/** A spent window of `agent`'s account that resets later. Surface windows
 *  meter an entry point and model windows one model, which the line does
 *  not know: neither stands for the account. All spent windows must reset
 *  before a turn runs again, so the latest reset wins. */
export function cachedLimitReset(
  snapshot: UsageLimitsSnapshot | null,
  agent: AgentType,
  now: number
): LimitReset | null {
  if (!snapshot || !turnsDrawOnReport(agent)) return null
  let best: { at: number; window: UsageWindow } | null = null
  for (const report of snapshot.reports) {
    if (!report.agents.includes(agent)) continue
    const figures = figuresOf(report.state)
    for (const window of figures?.windows ?? []) {
      if (window.used_percent < 100 || !window.resets_at) continue
      if (window.id.startsWith("weekly_surface:")) continue
      if (window.model_scope.length > 0) continue
      const at = Date.parse(window.resets_at)
      if (Number.isNaN(at) || at <= now) continue
      if (!best || at > best.at) best = { at, window }
    }
  }
  if (!best) return null
  const window =
    best.window.kind === "session"
      ? "session"
      : best.window.kind === "weekly"
        ? "weekly"
        : undefined
  return window ? { resetsAt: best.at, window } : { resetsAt: best.at }
}

/** How far apart a failed turn and the rejection its session reported may
 *  be and still be the same event. */
const SAME_FAILURE_MS = 60_000

/** The failed turn's own rejection, as its session reported it: the one
 *  nearest in time to the failure, whatever model or surface its window is
 *  scoped to. `undefined` when no rejection is this turn's; `null` when one
 *  is, but its reset is unknown or past — the turn then shows nothing. */
export function rejectionReset(
  snapshot: UsageLimitsSnapshot | null,
  agent: AgentType,
  conversationId: number | null,
  failedAt: number,
  now: number
): LimitReset | null | undefined {
  // Only this conversation's: another session of the agent may be another
  // account entirely.
  if (conversationId === null) return undefined
  // The nearest rejection is this turn's; only then is its reset judged —
  // a turn whose own reset has passed shows nothing, not a neighbour's.
  let best: {
    distance: number
    windowId: string
    resetsAt: string | null
  } | null = null
  for (const report of snapshot?.reports ?? []) {
    if (!report.agents.includes(agent)) continue
    for (const hit of report.rejections) {
      if (hit.conversation_id !== conversationId) continue
      const distance = Math.abs(Date.parse(hit.at) - failedAt)
      if (!(distance <= SAME_FAILURE_MS)) continue
      if (best && best.distance <= distance) continue
      best = { distance, windowId: hit.window_id, resetsAt: hit.resets_at }
    }
  }
  if (!best) return undefined
  if (!best.resetsAt) return null
  const at = Date.parse(best.resetsAt)
  if (Number.isNaN(at) || at <= now) return null
  const window =
    best.windowId === "five_hour"
      ? "session"
      : best.windowId.startsWith("weekly")
        ? "weekly"
        : undefined
  return window ? { resetsAt: at, window } : { resetsAt: at }
}

/**
 * The reset to show under a failed turn, or null for none: the failure's own
 * words, then the rejection its session reported at that moment, then the
 * cache. Codex writes its time in the clock of the machine it runs on, so
 * its words are read only where that is this machine's (`codexClockIsLocal`).
 */
export function limitResetFor(input: {
  message: string
  agent: AgentType | null
  conversationId: number | null
  snapshot: UsageLimitsSnapshot | null
  failedAt: number
  now: number
  codexClockIsLocal: boolean
}): LimitReset | null {
  const {
    message,
    agent,
    conversationId,
    snapshot,
    failedAt,
    now,
    codexClockIsLocal,
  } = input
  const fromText =
    claudeLimitReset(message, failedAt) ??
    (codexClockIsLocal ? codexLimitReset(message, failedAt) : null)
  if (fromText && fromText.resetsAt > now) return fromText
  if (!agent) return null
  const own = rejectionReset(snapshot, agent, conversationId, failedAt, now)
  if (own !== undefined) return own
  return cachedLimitReset(snapshot, agent, now)
}
