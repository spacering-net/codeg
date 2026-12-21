"use client"

import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

/** The agents page's host while the agents (re)load. */
export function MobileAgentsLoading() {
  const t = useTranslations("AcpAgentSettings")
  return (
    <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
      <Loader2 className="me-2 size-4 animate-spin" aria-hidden />
      {t("loadingAgents")}
    </div>
  )
}
