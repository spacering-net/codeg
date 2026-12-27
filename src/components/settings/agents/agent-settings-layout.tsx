"use client"

import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  Drawer,
  DrawerContent,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import { ScrollArea } from "@/components/ui/scroll-area"
import { cn } from "@/lib/utils"

import type { AgentSettingsParts } from "./agent-settings-parts"

/** The agents page's default layout (`AcpAgentSettings`' `renderLayout`). */
export function renderAgentSettingsLayout(parts: AgentSettingsParts) {
  return <AgentSettingsDesktopLayout parts={parts} />
}

/**
 * The agents over the whole page, and the settings of one in a drawer over
 * its right side. The list keeps its width under the drawer; what is still
 * seen of it opens another agent.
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
    <>
      <ScrollArea className="h-full">
        <div className="@container space-y-3 p-3 md:p-4">
          {toolbar}
          {error}
          {list}
        </div>
      </ScrollArea>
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
            "[&_[data-agent-header]]:pr-14"
          )}
        >
          <DrawerTitle className="sr-only">
            {detail ? t("list.settingsOf", { name: detail.name }) : null}
          </DrawerTitle>
          {detail?.content}
        </DrawerContent>
      </Drawer>
      {dialogs}
    </>
  )
}
