"use client"

import { Clock } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"

/** On the row of a stopped conversation that goes on by itself: when. */
export function WaitsUntil({
  until,
  className,
}: {
  until: string
  className?: string
}) {
  const t = useTranslations("StopCard.waiting")
  const locale = useLocale()
  const now = useNow(60_000)
  const time = resetClock(Date.parse(until), now, locale)
  const label = t("title", { time })
  return (
    <span
      data-slot="waits-until"
      className="inline-flex shrink-0 items-center gap-1"
      title={label}
    >
      <Clock className="size-3 text-muted-foreground" aria-hidden />
      <span aria-hidden className={className}>
        {time}
      </span>
      <span className="sr-only">{label}</span>
    </span>
  )
}
