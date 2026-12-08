"use client"

import { Gauge } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import type { WorkbenchChromeActionsProps } from "@/components/workbench/workbench-content"

/**
 * The Token usage route's entry in the window's top-right chrome cluster: the
 * way to the Subscription limits page that is always there. The status-bar
 * summary and the composer's link both go away when the limit reads or the
 * summary are switched off, and those switches live on the limits page — so
 * without this a user who turned them off could not get back to turn them on.
 */
export function TokenUsageChromeActions({
  buttonClassName,
  iconClassName,
}: WorkbenchChromeActionsProps) {
  const t = useTranslations("UsageLimits")
  const { setRoute } = useWorkbenchRoute()
  const label = t("summaryTitle")
  return (
    <Button
      variant="ghost"
      size="icon"
      className={buttonClassName}
      onClick={() => setRoute("usageLimits")}
      title={label}
      aria-label={label}
    >
      <Gauge className={iconClassName} />
    </Button>
  )
}
