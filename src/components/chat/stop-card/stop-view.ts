// What the card of a stopped conversation says and offers, worked out from
// what the backend answered. Nothing here asks for anything.

import {
  hasSignIn,
  isVendorKey,
} from "@/components/settings/agents/sources/source-view"
import type {
  AgentInstanceId,
  ConversationStop,
  Failure,
  OutReason,
  SourceSummary,
  StopOffer,
  StopRef,
} from "@/lib/agent-contract"

/** One button of the card. The first shown is the one to press. */
export type StopButton =
  | { type: "switch"; offer: StopOffer }
  /** Go on by itself at `until`. */
  | { type: "wait"; until: string }
  | { type: "retry" }
  | { type: "sign_in" }
  | { type: "change_key" }
  | { type: "turn_on" }
  /** Which sources the folder uses. */
  | { type: "folder" }

/** Whether a new key can be entered in Codeg: not one a CLI's own settings
 *  hold, or one of its own providers. */
export function keyIsOurs(source: SourceSummary | null): boolean {
  return !!source && (source.provider !== undefined || isVendorKey(source))
}

/** When what ran out starts over; `null` when that isn't known, or passed. */
export function resetsAt(
  stop: Pick<ConversationStop, "until">,
  now: number
): string | null {
  return stop.until && Date.parse(stop.until) > now ? stop.until : null
}

/**
 * The buttons for a stop of `reason`, best first. `source` is the one it ran
 * on, as far as it is known.
 */
export function stopButtons(
  stop: Pick<ConversationStop, "until" | "offers">,
  reason: OutReason,
  source: SourceSummary | null,
  now: number
): StopButton[] {
  const [best] = stop.offers ?? []
  const go: StopButton[] = best ? [{ type: "switch", offer: best }] : []
  const retry: StopButton = { type: "retry" }
  switch (reason) {
    case "usage_limit": {
      const until = resetsAt(stop, now)
      return [...go, until ? { type: "wait", until } : retry]
    }
    case "no_balance":
      return [...go, retry]
    case "signed_out":
      return [!source || hasSignIn(source) ? { type: "sign_in" } : retry, ...go]
    case "key_refused":
      return [keyIsOurs(source) ? { type: "change_key" } : retry, ...go]
    case "removed":
      return go
    case "not_in_this_folder":
      return [...go, { type: "folder" }]
    case "turned_off":
      return [{ type: "turn_on" }, ...go]
    case "service_down":
    case "other":
      return [retry, ...go]
  }
}

/** The others to do the same with, as they were shown when they were ticked. */
export interface TickedOthers {
  /** The offer they were shown for. */
  to: AgentInstanceId
  refs: StopRef[]
  /** Going on there costs by use. */
  paid: boolean
}

/** Whether what was ticked is what would be done with `offer`: another one may
 *  take other conversations, or cost more. */
export function tickHolds(
  ticked: TickedOthers,
  offer: StopOffer,
  paid: boolean
): boolean {
  if (ticked.paid !== paid) return false
  if (ticked.to === offer.instance) return true
  // What costs by use says so on its own button first, and for how many.
  if (paid) return false
  const others = offer.others ?? []
  return (
    others.length === ticked.refs.length &&
    others.every((one) =>
      ticked.refs.some(
        (ref) =>
          ref.conversation_id === one.conversation_id &&
          ref.attempt_id === one.attempt_id
      )
    )
  )
}

/** What ran out, for the words: an allowance by its period, or by the one
 *  model it is for. */
export type LimitWords = "five_hour" | "weekly" | "monthly" | "model" | "any"

/** By the usage reports' ids or an agent's own: `weekly_model:opus` and
 *  `seven_day` are both weekly. */
export function limitWords(failure: Failure | undefined): LimitWords {
  const limit = failure?.limit
  if (limit?.scope.type === "model") return "model"
  const window = limit?.window_id ?? ""
  if (window.startsWith("five_hour")) return "five_hour"
  if (/^(weekly|seven_day)/.test(window)) return "weekly"
  if (window.startsWith("monthly")) return "monthly"
  return "any"
}

/** What is left until `at`, in the two largest units that say something. */
export interface TimeLeft {
  days: number
  hours: number
  minutes: number
}

const MINUTE = 60_000

export function timeLeft(at: string, now: number): TimeLeft {
  const total = Math.max(1, Math.ceil((Date.parse(at) - now) / MINUTE))
  const days = Math.floor(total / (24 * 60))
  const hours = Math.floor((total % (24 * 60)) / 60)
  return { days, hours, minutes: days > 0 ? 0 : total % 60 }
}
