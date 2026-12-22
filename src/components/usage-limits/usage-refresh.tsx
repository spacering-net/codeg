"use client"

import { RefreshCw } from "lucide-react"
import { useTranslations } from "next-intl"
import { useCallback, useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { usageLimitsRefresh } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { UsageReport } from "@/lib/types"
import { refreshWait } from "@/lib/usage-limits/format"
import { cn } from "@/lib/utils"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

/**
 * Shared manual-refresh action for usage limit surfaces.
 *
 * The backend skips a location read too recently (or told to wait), and
 * answers with nothing changed: when none of the asked-for ones started,
 * say why and for how long rather than look dead. Local `pendingIds` tracks
 * single-report requests immediately while the backend runs async discovery
 * before setting `report.fetching = true`.
 */
export function useUsageLimitsRefresh() {
  const t = useTranslations("UsageLimits")
  const offer = useUsageLimitsStore((s) => s.offer)
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(
    () => new Set()
  )
  const pendingRef = useRef<Set<string>>(new Set())
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const refresh = useCallback(
    (ids?: string[]) => {
      const tracked = ids?.filter((id) => !pendingRef.current.has(id)) ?? []
      if (ids && ids.length > 0 && tracked.length === 0) return

      if (tracked.length > 0) {
        for (const id of tracked) pendingRef.current.add(id)
        setPendingIds(new Set(pendingRef.current))
      }

      const reqIds = ids ? tracked : undefined
      usageLimitsRefresh({ ids: reqIds, manual: true })
        .then((next) => {
          offer(next)
          const asked = next.reports.filter(
            (r) => !reqIds || reqIds.includes(r.id)
          )
          if (asked.length === 0 || asked.some((r) => r.fetching)) return
          const at = Date.now()
          const wait = Math.min(...asked.map((r) => refreshWait(r, at)))
          if (wait <= 0) return
          const seconds = Math.ceil(wait / 1000)
          toast.info(
            seconds < 120
              ? t("refreshWaitSeconds", { seconds })
              : t("refreshWaitMinutes", { minutes: Math.ceil(seconds / 60) })
          )
        })
        .catch((error) => toast.error(toErrorMessage(error)))
        .finally(() => {
          if (tracked.length === 0) return
          for (const id of tracked) pendingRef.current.delete(id)
          if (mountedRef.current) {
            setPendingIds(new Set(pendingRef.current))
          }
        })
    },
    [offer, t]
  )

  const isPending = useCallback(
    (id: string) => pendingIds.has(id),
    [pendingIds]
  )

  return { refresh, isPending }
}

export function UsageReportRefreshButton({
  report,
  onRefresh,
  pending = false,
  compact = false,
  className,
}: {
  report: UsageReport
  onRefresh: (id: string) => void
  pending?: boolean
  compact?: boolean
  className?: string
}) {
  const t = useTranslations("UsageLimits")
  const busy = report.fetching || pending
  const label = report.refresh === "manual" ? t("refreshManual") : t("refresh")

  return (
    <Button
      type="button"
      size={compact ? "icon-xs" : "icon"}
      variant="ghost"
      className={cn(
        "text-muted-foreground",
        compact ? "-my-1 -me-1" : "size-7",
        className
      )}
      disabled={busy}
      aria-busy={busy || undefined}
      title={label}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation()
        onRefresh(report.id)
      }}
    >
      <span
        aria-hidden="true"
        className={cn("inline-flex", busy && "animate-spin")}
      >
        <RefreshCw className={compact ? "size-3" : "size-3.5"} />
      </span>
    </Button>
  )
}
