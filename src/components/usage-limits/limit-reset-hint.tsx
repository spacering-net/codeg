"use client"

import { Clock } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { createContext, useContext, useEffect, useState } from "react"

import { useTurnAgent } from "@/components/message/turn-agent-context"
import { useRemoteConnection } from "@/contexts/remote-connection-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { isDesktop, isRemoteDesktopMode } from "@/lib/transport"
import { resetClock } from "@/lib/usage-limits/format"
import { limitResetFor, looksLikeLimit } from "@/lib/usage-limits/limit-reset"
import { recentTurnFailure } from "@/lib/usage-limits/turn-failures"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

/** The failure text whose reset time the limit card under it already says. */
const CardedFailureContext = createContext<string | null>(null)

export const CardedFailureProvider = CardedFailureContext.Provider

/**
 * Under a turn that hit a usage limit in this window: when the limit resets,
 * and a way to the limits page (plan §8). Shown only, never acted on — no
 * automatic retry. Nothing when no reliable reset time is known, when the
 * limit card says it, and for a failure from an earlier run.
 */
export function LimitResetHint({ message }: { message: string }) {
  const carded = useContext(CardedFailureContext)
  // Failures of this window, noted when they arrived (`noteTurnFailure`):
  // the live line and its redraw from the transcript read the same note.
  const recent = recentTurnFailure(message)
  if (!recent || !(recent.limit || looksLikeLimit(message))) return null
  if (carded !== null && carded.trim() === message.trim()) return null
  return <ResetLine message={message} failedAt={recent.at} />
}

function ResetLine({
  message,
  failedAt,
}: {
  message: string
  failedAt: number
}) {
  const t = useTranslations("UsageLimits")
  const locale = useLocale()
  const { agentType: agent, conversationId } = useTurnAgent()
  const snapshot = useUsageLimitsStore((s) => s.snapshot)
  const ensure = useUsageLimitsStore((s) => s.ensure)
  const route = useOptionalWorkbenchRoute()
  const remote = useRemoteConnection()?.connection ?? null
  const [now, setNow] = useState(() => Date.now())

  useEffect(() => {
    ensure()
    const id = window.setInterval(() => setNow(Date.now()), 30_000)
    return () => window.clearInterval(id)
  }, [ensure])

  const reset = limitResetFor({
    message,
    agent,
    conversationId,
    snapshot,
    failedAt,
    now,
    codexClockIsLocal: isDesktop() && !isRemoteDesktopMode() && !remote,
  })
  if (!reset || reset.resetsAt <= now) return null

  const total = Math.ceil((reset.resetsAt - now) / 60_000)
  const hours = Math.floor(total / 60)
  const minutes = total % 60
  const relative =
    hours > 0 ? t("relHours", { hours, minutes }) : t("relMinutes", { minutes })
  const time = resetClock(reset.resetsAt, now, locale)
  const text =
    reset.window === "session"
      ? t("resetLineSession", { time, relative })
      : reset.window === "weekly"
        ? t("resetLineWeekly", { time, relative })
        : t("resetLine", { time, relative })

  return (
    <div
      data-testid="limit-reset"
      className="flex flex-wrap items-center gap-1.5 ps-5 text-xs text-muted-foreground"
    >
      <Clock className="size-3 shrink-0" aria-hidden="true" />
      <span>{text}</span>
      {route ? (
        <>
          <span aria-hidden="true">·</span>
          <button
            type="button"
            className="text-primary hover:underline"
            onClick={() => route.setRoute("usageLimits")}
          >
            {t("viewLimits")}
          </button>
        </>
      ) : null}
    </div>
  )
}
