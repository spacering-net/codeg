import { formatTimeAgo } from "@/lib/relative-time"

const HOUR = 3_600_000
const DAY = 24 * HOUR

function localDay(at: number, daysAgo = 0): number {
  const d = new Date(at)
  return new Date(
    d.getFullYear(),
    d.getMonth(),
    d.getDate() - daysAgo
  ).getTime()
}

/**
 * A list row's time, as a phone's lists say it: within the hour how long
 * ago ("5 minutes ago"), then the clock today, "yesterday", the weekday
 * within the week, and the date after that (with the year once it is not
 * this one's).
 */
export function formatRowTime(at: number, now: number, locale: string): string {
  if (now - at < HOUR) return formatTimeAgo(at, now, locale)
  if (at >= localDay(now)) {
    return new Intl.DateTimeFormat(locale, {
      hour: "2-digit",
      minute: "2-digit",
    }).format(at)
  }
  if (at >= localDay(now, 1)) {
    return new Intl.RelativeTimeFormat(locale, { numeric: "auto" }).format(
      -1,
      "day"
    )
  }
  if (at >= localDay(now, 6)) {
    return new Intl.DateTimeFormat(locale, { weekday: "short" }).format(at)
  }
  const sameYear = new Date(at).getFullYear() === new Date(now).getFullYear()
  return new Intl.DateTimeFormat(
    locale,
    sameYear
      ? { month: "numeric", day: "numeric" }
      : { year: "numeric", month: "numeric", day: "numeric" }
  ).format(at)
}

/** How long a turn has run: whole minutes, then whole hours, then days. */
export function formatRowDuration(ms: number, locale: string): string {
  const minutes = Math.max(0, Math.floor(ms / 60_000))
  const [value, unit] =
    minutes < 60
      ? [Math.max(1, minutes), "minute"]
      : minutes < 24 * 60
        ? [Math.floor(minutes / 60), "hour"]
        : [Math.floor(ms / DAY), "day"]
  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit,
    unitDisplay: "short",
  }).format(value)
}

/** The time groups a phone's list of past conversations falls into. */
export const ROW_TIME_GROUPS = [
  "today",
  "yesterday",
  "previous7Days",
  "previous30Days",
  "older",
] as const
export type RowTimeGroup = (typeof ROW_TIME_GROUPS)[number]

/** Which group `at` is in: local calendar days, as the sidebar's "Recent"
 *  section counts them. */
export function rowTimeGroupOf(at: number | null, now: number): RowTimeGroup {
  if (at == null) return "older"
  if (at >= localDay(now)) return "today"
  if (at >= localDay(now, 1)) return "yesterday"
  if (at >= localDay(now, 6)) return "previous7Days"
  if (at >= localDay(now, 29)) return "previous30Days"
  return "older"
}
