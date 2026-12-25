"use client"

/**
 * What a usage limit did to the conversation, in words: the "switched" and
 * "why not switched" notices in the transcript, and the line over the
 * composer while the conversation moves or waits for a limit to reset.
 */

import { useCallback } from "react"
import { useLocale, useTranslations } from "next-intl"
import { ArrowRightLeft, Clock } from "lucide-react"

import { HistoryUnreadableText } from "@/components/chat/history-unreadable"
import { useAccountName } from "@/components/chat/move-accounts"
import { useModelLabel } from "@/components/message/model-label-context"
import { useOwnConnection } from "@/components/message/own-connection-context"
import { Button } from "@/components/ui/button"
import { useAcpActions } from "@/contexts/acp-connections-context"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"
import type {
  AgentInstanceId,
  LimitKind,
  SessionView,
  Timestamp,
} from "@/lib/agent-contract"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

type HitKey =
  | "five_hour"
  | "weekly"
  | "monthly"
  | "other"
  | "credits"
  | "not_entitled"

/** Which words a limit gets: what ran out, else the window it names, by the
 *  usage reports' ids or an agent's own (`weekly_model:opus` and `seven_day`
 *  are weekly ones). */
function hitKey(kind: LimitKind | undefined, window?: string): HitKey {
  if (kind === "credits" || kind === "not_entitled") return kind
  if (window?.startsWith("five_hour")) return "five_hour"
  if (window && /^(weekly|seven_day)/.test(window)) return "weekly"
  if (window?.startsWith("monthly")) return "monthly"
  return "other"
}

export interface LimitDescription {
  account: AgentInstanceId
  kind?: LimitKind
  window?: string
  /** The model, for a limit on that model alone. */
  model?: string | null
  resetsAt?: Timestamp
}

/** A reset time as the clock reads it; `null` for none, or one unreadable. */
function clockOf(
  at: Timestamp | undefined,
  now: number,
  locale: string
): string | null {
  const ms = at ? Date.parse(at) : Number.NaN
  return Number.isNaN(ms) ? null : resetClock(ms, now, locale)
}

/** "{account} reached its 5-hour limit (resets 14:00)", without a full stop:
 *  the start of every sentence about a limit. */
export function useLimitText(): (
  limit: LimitDescription,
  now: number
) => string {
  const t = useTranslations("UsageLimitRelay")
  const locale = useLocale()
  const nameOf = useAccountName()
  const modelLabel = useModelLabel()
  return useCallback(
    (limit, now) => {
      const account = nameOf(limit.account)
      const key = hitKey(limit.kind, limit.window)
      const hit = limit.model
        ? t(`hitModel.${key}`, {
            account,
            model: modelLabel(limit.model) ?? limit.model,
          })
        : t(`hit.${key}`, { account })
      const time = clockOf(limit.resetsAt, now, locale)
      return time ? t("hitResets", { hit, time }) : hit
    },
    [locale, modelLabel, nameOf, t]
  )
}

/** Whether a notice is about the account the conversation runs on: the two a
 *  usage limit writes, and the one after a move whose account can't read the
 *  history. */
export function isRelayNotice(part: AdaptedNoticePart): boolean {
  return (
    part.code === "account_switched" ||
    part.code === "account_not_switched" ||
    part.code === "history_unreadable"
  )
}

/** The sentence of a relay notice (`isRelayNotice`). */
export function RelayNoticeText({ part }: { part: AdaptedNoticePart }) {
  switch (part.code) {
    case "account_switched":
      return <SwitchedText part={part} />
    case "history_unreadable":
      return <HistoryUnreadableText part={part} />
    default:
      return <NotSwitchedText part={part} />
  }
}

function SwitchedText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("UsageLimitRelay")
  const nameOf = useAccountName()
  const modelLabel = useModelLabel()
  const limitText = useLimitText()
  const now = useNow(60_000)
  const { from, to, window, resets_at, model } = part.params ?? {}
  if (!from || !to) return <>{part.text}</>
  const hit = limitText({ account: from, window, resetsAt: resets_at }, now)
  return (
    <>
      {model
        ? t("switchedModel", {
            hit,
            to: nameOf(to),
            model: modelLabel(model) ?? model,
          })
        : t("switched", { hit, to: nameOf(to) })}
    </>
  )
}

/** The reasons said with nothing but themselves. */
const PLAIN_REASONS = [
  "no_backup",
  "all_exhausted",
  "sign_in_needed",
  "no_model",
  "max_tries",
  "move_failed",
  "pinned",
  "archived",
  "unconfirmed",
] as const
type PlainReason = (typeof PLAIN_REASONS)[number]

function isPlainReason(reason: string | undefined): reason is PlainReason {
  return (PLAIN_REASONS as readonly string[]).includes(reason ?? "")
}

function NotSwitchedText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("UsageLimitRelay.notSwitched")
  const locale = useLocale()
  const modelLabel = useModelLabel()
  const now = useNow(60_000)
  const { reason, earliest_reset, model, tries, error } = part.params ?? {}
  const time = clockOf(earliest_reset, now, locale)
  if (reason === "all_exhausted" && time) {
    return <>{t("allExhaustedReset", { time })}</>
  }
  if (reason === "no_model" && model) {
    return <>{t("noModelNamed", { model: modelLabel(model) ?? model })}</>
  }
  if (reason === "max_tries" && tries) {
    return <>{t("maxTriesCount", { tries })}</>
  }
  if (reason === "move_failed" && error) {
    return <>{t("moveFailedError", { error })}</>
  }
  if (isPlainReason(reason)) return <>{t(`reason.${reason}`)}</>
  // A reason newer than this build: the backend's own sentence says it.
  return <>{part.text || t("reason.other")}</>
}

/**
 * The line over the composer while the conversation is moving to another
 * account, or while its turn waits for a usage limit to reset. Both are the
 * live session's; the host passes none for a history transcript.
 */
export function RelayStatusLine({
  session,
  account,
}: {
  session: SessionView
  /** The account the conversation runs on. */
  account: AgentInstanceId
}) {
  if (session.relay?.state === "moving") {
    return <MovingLine to={session.relay.to} />
  }
  if (session.retry?.limit) {
    return <ParkedLine retry={session.retry} account={account} />
  }
  return null
}

const LINE_CLASS =
  "flex shrink-0 items-start gap-1.5 px-4 py-1.5 text-xs text-muted-foreground"

function MovingLine({ to }: { to: AgentInstanceId }) {
  const t = useTranslations("UsageLimitRelay")
  const nameOf = useAccountName()
  return (
    <div role="status" data-testid="relay-moving" className={LINE_CLASS}>
      <ArrowRightLeft className="mt-px size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0 wrap-break-word">
        {t("moving", { to: nameOf(to) })}
      </span>
    </div>
  )
}

function ParkedLine({
  retry,
  account,
}: {
  retry: NonNullable<SessionView["retry"]>
  account: AgentInstanceId
}) {
  const t = useTranslations("UsageLimitRelay")
  const locale = useLocale()
  const limitText = useLimitText()
  const now = useNow(60_000)
  // Only who drives the conversation may stop its turn.
  const own = useOwnConnection()
  const limit = retry.limit
  const hit = limitText(
    {
      account,
      kind: limit?.kind,
      window: limit?.window_id,
      model: limit?.scope.type === "model" ? limit.scope.model_id : null,
    },
    now
  )
  const time = clockOf(retry.next_at, now, locale)
  return (
    <div role="status" data-testid="relay-parked" className={LINE_CLASS}>
      <Clock className="mt-px size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0 wrap-break-word">
        {time ? t("parkedUntil", { hit, time }) : t("parked", { hit })}
      </span>
      {own ? <StopWaitingButton contextKey={own.contextKey} /> : null}
    </div>
  )
}

/** Ends the waiting turn: the composer's Stop, where the wait is said. */
function StopWaitingButton({ contextKey }: { contextKey: string }) {
  const t = useTranslations("UsageLimitRelay")
  const { cancel } = useAcpActions()
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className="-my-1 ms-auto"
      onClick={() => {
        cancel(contextKey).catch((error: unknown) =>
          console.error("[RelayStatusLine] cancel:", error)
        )
      }}
    >
      {t("dontWait")}
    </Button>
  )
}
