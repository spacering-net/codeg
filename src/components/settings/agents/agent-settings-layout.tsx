"use client"

import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  Drawer,
  DrawerContent,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import { cn } from "@/lib/utils"

import type { AgentSettingsParts } from "./agent-settings-parts"

/** The agents page's default layout (`AcpAgentSettings`' `renderLayout`). */
export function renderAgentSettingsLayout(parts: AgentSettingsParts) {
  return <AgentSettingsDesktopLayout parts={parts} />
}

/**
 * The agents over the whole page, and the settings of one in a drawer over
 * its right side. Where the page is wide enough the list makes room for the
 * drawer, so another agent is one click away.
 */
export function AgentSettingsDesktopLayout({
  parts,
}: {
  parts: AgentSettingsParts
}) {
  const t = useTranslations("AcpAgentSettings")
  const { loading, toolbar, error, list, selected, select, detail, dialogs } =
    parts
  if (loading) {
    return (
      <div className="flex h-full items-center justify-center text-sm text-muted-foreground">
        <Loader2 className="me-2 size-4 animate-spin" aria-hidden />
        {t("loadingAgents")}
      </div>
    )
  }
  return (
    <div className="@container h-full">
      <div className="flex h-full">
        <div className="@container min-w-0 flex-1 space-y-3 overflow-y-auto p-3 md:p-4">
          {toolbar}
          {error}
          {list}
        </div>
        {selected !== null ? (
          // The drawer's width, which stands over the page.
          <div
            aria-hidden
            className="hidden w-[36.5rem] shrink-0 @min-[50rem]:block"
          />
        ) : null}
      </div>
      <Drawer
        open={selected !== null}
        onOpenChange={(open) => {
          if (!open) select(null)
        }}
        swipeDirection="right"
      >
        <DrawerContent
          className={cn(
            SIDE_PANEL_CONTENT_CLASS,
            // The header's own controls end where the close button begins.
            "[--detail-surface:var(--color-popover)] [&_[data-agent-header]]:pe-14"
          )}
        >
          <DrawerTitle className="sr-only">
            {detail ? t("list.settingsOf", { name: detail.name }) : null}
          </DrawerTitle>
          {detail?.content}
        </DrawerContent>
      </Drawer>
      {dialogs}
    </div>
  )
}
