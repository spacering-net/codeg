"use client"

import {
  CheckCircleIcon,
  CircleStop,
  Clock,
  Hourglass,
  Loader2,
  ShieldAlert,
  XCircleIcon,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { Badge } from "@/components/ui/badge"
import { usePausedUntil } from "@/hooks/use-paused-until"
import type { CollabAgent, CollabAgentStatus } from "@/lib/collab"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

function StatusIcon({ status }: { status: CollabAgentStatus }) {
  switch (status) {
    case "running":
      return (
        <span
          aria-hidden="true"
          className="pointer-events-none inline-flex size-3 shrink-0 animate-spin"
        >
          <Loader2 className="size-full" />
        </span>
      )
    case "waiting_for_user":
      return <ShieldAlert aria-hidden="true" className="text-tone-warning" />
    case "waiting_for_limit":
      return <Clock aria-hidden="true" className="text-muted-foreground" />
    case "waiting_for_agents":
      return <Hourglass aria-hidden="true" className="text-muted-foreground" />
    case "completed":
      return (
        <CheckCircleIcon aria-hidden="true" className="text-tone-success" />
      )
    case "stopped":
      return <CircleStop aria-hidden="true" className="text-muted-foreground" />
    case "failed":
      return <XCircleIcon aria-hidden="true" className="text-tone-danger" />
  }
}

/** How an agent another one started stands. */
export function CollabStatusBadge({ status }: { status: CollabAgentStatus }) {
  const t = useTranslations("Folder.chat.collab.status")
  return (
    <Badge className="gap-1.5 rounded-4xl text-xs" variant="secondary">
      <StatusIcon status={status} />
      {t(status)}
    </Badge>
  )
}

/** The same for one agent, saying when it goes on while a usage limit holds
 *  it. */
export function CollabAgentBadge({
  agent,
}: {
  agent: Pick<CollabAgent, "conversation_id" | "status">
}) {
  const until = usePausedUntil(
    agent.status === "waiting_for_limit" ? agent.conversation_id : null
  )
  return until ? (
    <LimitBadge until={until} />
  ) : (
    <CollabStatusBadge status={agent.status} />
  )
}

function LimitBadge({ until }: { until: string }) {
  const t = useTranslations("Folder.chat.delegation.status")
  const locale = useLocale()
  const time = resetClock(Date.parse(until), useNow(60_000), locale)
  return (
    <Badge className="gap-1.5 rounded-4xl text-xs" variant="secondary">
      <StatusIcon status="waiting_for_limit" />
      {t("paused", { time })}
    </Badge>
  )
}
