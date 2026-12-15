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
 *
 * Pages visited while on the route stay mounted (`keepPages`, up to
 * `KEPT_PAGES_MAX`, least recently shown dropped first): the one shown is
 * on screen, the others `invisible` + `inert` in place, so going back to
 * one finds its frame as it was. Their dialogs portal elsewhere, so a
 * hidden page's are drawn closed (`OverlayHostHiddenProvider`) until it is
 * shown again. A kept page goes once its extension is
 * disabled, reloaded or updated (a new activation), or the panel is no
 * longer offered as a page. Never reordered: moving an iframe in the DOM
 * reloads it.
 */

import { useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { WorkbenchPageTitle } from "@/components/workbench/workbench-page-title"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
  PanelKey,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import {
  selectPanel,
  useExtensionsStore,
  type ExtensionPanelEntry,
} from "@/stores/extensions-store"

import { ExtensionPanelHost } from "./panel-host"
import {
  ExtensionPanelShownProvider,
  useExtensionPanelContext,
} from "./panel-context"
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

/** How many visited pages stay mounted, the one shown included. */
export const KEPT_PAGES_MAX = 5

/** A visited page kept mounted. */
export interface KeptPage {
  key: PanelKey
  /** The activation it was opened with. */
  activation: ExtensionContributions["activation"]
  /** When it was last the one shown (larger: later). */
  used: number
}

/**
 * The pages to keep mounted once `shown` (the page's panel, if any) is on
 * screen: `kept` without the pages no longer offered as a page at the
 * activation they were opened with, `shown` added or marked last used, and
 * the least recently shown dropped past `KEPT_PAGES_MAX`. Order is kept.
 * `kept` itself when nothing changes.
 */
export function keepPages(
  kept: readonly KeptPage[],
  shown: ExtensionPanelEntry | null,
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): readonly KeptPage[] {
  let next = kept.filter((page) => {
    const entry = selectPanel(extensions, page.key)
    return (
      entry !== null &&
      entry.view.panel.placements.includes("page") &&
      entry.extension.activation === page.activation
    )
  })
  if (shown) {
    const key = shown.view.key
    const latest = next.reduce((max, page) => Math.max(max, page.used), 0)
    const at = next.findIndex((page) => page.key === key)
    if (at === -1) {
      next = [
        ...next,
        { key, activation: shown.extension.activation, used: latest + 1 },
      ]
    } else if (next[at].used !== latest) {
      next = next.map((page, index) =>
        index === at ? { ...page, used: latest + 1 } : page
      )
    }
  }
  while (next.length > KEPT_PAGES_MAX) {
    const oldest = next.reduce((min, page) =>
      page.key !== shown?.view.key && page.used < min.used ? page : min
    )
    next = next.filter((page) => page !== oldest)
  }
  const same =
    next.length === kept.length &&
    next.every((page, index) => page === kept[index])
  return same ? kept : next
}

export function ExtensionPage() {
  const enabled = useExtensionUiEnabled()
  const route = useOptionalWorkbenchRoute()
  const entry = usePagePanel()
  const context = useExtensionPanelContext()
  const extensions = useExtensionsStore((state) => state.extensions)

  const openConversations = route?.openConversations
  useEffect(() => {
    if (!enabled) openConversations?.()
  }, [enabled, openConversations])

  // Adjusted while rendering (React's "storing information from previous
  // renders"), so a page opened is mounted in the same commit.
  const [kept, setKept] = useState<readonly KeptPage[]>([])
  const pages = enabled ? keepPages(kept, entry, extensions) : []
  if (pages !== kept && (pages.length > 0 || kept.length > 0)) {
    setKept(pages)
  }

  if (!enabled) return null
  const shownKey: PanelKey | null = entry?.view.key ?? null
  return (
    <div className="relative flex h-full min-h-0 flex-col">
      {pages.map((page) => {
        const shown = page.key === shownKey
        return (
          <div
            key={page.key}
            data-extension-page={page.key}
            className={cn(
              "absolute inset-0 flex min-h-0 flex-col",
              !shown && "invisible"
            )}
            inert={!shown || undefined}
          >
            {/* Its dialogs and drawers portal out of this wrapper: they
                hide with it (`overlay-host-hidden`). */}
            <OverlayHostHiddenProvider hidden={!shown}>
              <ExtensionPanelShownProvider shown={shown}>
                <ExtensionPanelHost
                  panelKey={page.key}
                  placement="page"
                  context={context}
                  launchTarget
                  className="min-h-0 flex-1"
                />
              </ExtensionPanelShownProvider>
            </OverlayHostHiddenProvider>
          </div>
        )
      })}
      {entry ? null : <PageUnavailable />}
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
