"use client"

/**
 * The `extension` workbench route (plan §8.2 "全页", deltas D44): the page
 * shows `<ExtensionPanelHost placement="page">` for the store's
 * `pageTarget`; the title strip shows the panel title and, in small grey
 * text after it, the extension name (left out when the title already says
 * it, `nameHint`).
 * Registered in `WORKBENCH_ROUTES` / `WORKBENCH_ROUTE_STRIPS`. Export names
 * are final; both take no props. The panel's header actions are
 * `./page-actions` (`WORKBENCH_ROUTE_CHROME_ACTIONS`).
 *
 * The target is kept in memory only (not in the address). Leaving the route
 * does not clear it: the next page opened replaces it, so the sidebar row of
 * the page being shown stays selected without a gap. Switching extensions
 * off while the page shows leaves it for the conversations.
 */

import { useEffect, useMemo } from "react"
import { useTranslations } from "next-intl"

import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useExtensionText } from "@/lib/extensions/text"
import type { PanelKey } from "@/lib/extensions/types.gen"
import {
  selectPanel,
  useExtensionsStore,
  type ExtensionPanelEntry,
} from "@/stores/extensions-store"

import { ExtensionPanelHost } from "./panel-host"
import { useExtensionPanelContext } from "./panel-context"
import {
  nameHint,
  useExtensionName,
  useExtensionUiEnabled,
} from "./use-extension-ui"

/** The page's panel: the target, while it is contributed and may open as a
 *  page. The page's header actions (`./page-actions`) read it too. */
export function usePagePanel(): ExtensionPanelEntry | null {
  const target = useExtensionsStore((state) => state.pageTarget)
  const extensions = useExtensionsStore((state) => state.extensions)
  return useMemo(() => {
    if (!target) return null
    const entry = selectPanel(extensions, target)
    return entry && entry.view.panel.placements.includes("page") ? entry : null
  }, [extensions, target])
}

export function ExtensionPage() {
  const enabled = useExtensionUiEnabled()
  const route = useOptionalWorkbenchRoute()
  const entry = usePagePanel()
  const context = useExtensionPanelContext()

  const openConversations = route?.openConversations
  useEffect(() => {
    if (!enabled) openConversations?.()
  }, [enabled, openConversations])

  if (!enabled) return null
  if (!entry) return <PageUnavailable />
  const key: PanelKey = entry.view.key
  return (
    <div className="flex h-full min-h-0 flex-col">
      <ExtensionPanelHost
        panelKey={key}
        placement="page"
        context={context}
        launchTarget
        className="min-h-0 flex-1"
      />
    </div>
  )
}

export function ExtensionPageTitle() {
  const enabled = useExtensionUiEnabled()
  const entry = usePagePanel()
  const text = useExtensionText()
  const nameOf = useExtensionName()
  const t = useTranslations("extensions.U3")

  if (!enabled) return null
  if (!entry) return <WorkbenchPageTitle title={t("page.untitled")} />
  const title = text(entry.view.panel.title).trim() || entry.view.panel.id
  const name = nameHint(nameOf(entry.extension), title)
  return (
    <WorkbenchPageTitle
      title={title}
      trail={
        name !== null ? (
          <span
            data-extension-page-name=""
            className="min-w-0 shrink truncate ps-1 text-[0.6875rem] leading-none text-muted-foreground"
          >
            {name}
          </span>
        ) : undefined
      }
    />
  )
}

function PageUnavailable() {
  const t = useTranslations("extensions.U3")
  return (
    <div
      role="status"
      className="flex h-full min-h-0 items-center justify-center p-6 text-center text-xs text-muted-foreground"
    >
      {t("page.unavailable")}
    </div>
  )
}
