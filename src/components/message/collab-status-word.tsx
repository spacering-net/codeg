"use client"

import { useLocale, useTranslations } from "next-intl"

import { useElapsedLabel } from "@/hooks/use-elapsed-label"
import type { StepStatus } from "@/lib/activity/types"
import type { CollabAgentStatus } from "@/lib/collab"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

/** How an agent stands, as a step of the activity timeline shows it. */
export function collabStepStatus(status: CollabAgentStatus): StepStatus {
  switch (status) {
    case "running":
    case "waiting_for_limit":
    case "waiting_for_agents":
      return "running"
    case "waiting_for_user":
      return "awaiting"
    case "completed":
      return "succeeded"
    case "failed":
      return "failed"
    case "stopped":
      return "cancelled"
  }
}

/**
 * How an agent stands in words, at the end of its line: amber while it waits
 * for the user, in the failure colour once it failed. `durationMs`, how long
 * it took, follows one that is through; `clock`, how long it has been at it,
 * one that runs, unless a usage limit holds it until `pausedUntil`.
 */
export function CollabStatusWord({
  status,
  durationMs = null,
  clock = null,
  pausedUntil = null,
}: {
  status: CollabAgentStatus
  durationMs?: number | null
  clock?: string | null
  pausedUntil?: string | null
}) {
  const t = useTranslations("Folder.chat.collab.status")
  const elapsedLabel = useElapsedLabel()
  if (pausedUntil) return <PausedWord until={pausedUntil} />
  const took = elapsedLabel(durationMs)
  const after = took ? ` · ${took}` : ""
  switch (status) {
    case "waiting_for_user":
      return <span className="text-tone-warning">{t(status)}</span>
    case "failed":
      return (
        <span className="text-tone-danger">
          {t(status)}
          {after}
        </span>
      )
    case "running":
      return (
        <>
          {t(status)}
          {clock ? <span aria-hidden="true">{` ${clock}`}</span> : null}
        </>
      )
    default:
      return (
        <>
          {t(status)}
          {after}
        </>
      )
  }
}

function PausedWord({ until }: { until: string }) {
  const t = useTranslations("Folder.chat.delegation.status")
  const locale = useLocale()
  const time = resetClock(Date.parse(until), useNow(60_000), locale)
  return <>{t("paused", { time })}</>
}
