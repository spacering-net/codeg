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
 * The panels are not drawn by the route's own component (`ExtensionPage`,
 * mounted only while the route is): a page may outlive the route. Each host
 * of the workbench pages (`../workbench/workbench-overlay`, the phone's
 * `MobileExtensionHost`) holds them with `useExtensionPages` and draws
 * `ExtensionPages` in a place that stays while there are any.
 *
 * A page left — for another extension's page or any other view — is
 * unmounted at once, unless its extension keeps its pages alive
 * (`keepPagesAlive`: the user's choice, else the manifest's): then it stays,
 * `invisible` + `inert`, so going back finds its frame as it was. Its
 * dialogs portal elsewhere, so a hidden page's are drawn closed
 * (`OverlayHostHiddenProvider`) until it is shown again. A kept page goes
 * once its extension is disabled, reloaded or updated (a new activation),
 * the panel is no longer offered as a page, or the user stops keeping it.
 * Never reordered: moving an iframe in the DOM reloads it.
 */

import { memo, useEffect, useMemo, useState } from "react"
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

/** A page mounted: the one shown, or one its extension keeps alive. */
export interface KeptPage {
  key: PanelKey
  /** The activation it was opened with. */
  activation: ExtensionContributions["activation"]
}

/**
 * The pages to have mounted once `shown` (the panel on screen as a page, if
 * any) is: of `kept`, those still offered as a page at the activation they
 * were opened with that are shown or kept alive by their extension; `shown`
 * added last when it is not among them. Order is kept. `kept` itself when
 * nothing changes.
 */
export function keepPages(
  kept: readonly KeptPage[],
  shown: ExtensionPanelEntry | null,
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>
): readonly KeptPage[] {
  const shownKey = shown?.view.key ?? null
  const next = kept.filter((page) => {
    const entry = selectPanel(extensions, page.key)
    return (
      entry !== null &&
      entry.view.panel.placements.includes("page") &&
      entry.extension.activation === page.activation &&
      (page.key === shownKey || entry.extension.keepPagesAlive === true)
    )
  })
  if (shown && !next.some((page) => page.key === shownKey)) {
    next.push({
      key: shown.view.key,
      activation: shown.extension.activation,
    })
  }
  const same =
    next.length === kept.length &&
    next.every((page, index) => page === kept[index])
  return same ? kept : next
}

export interface ExtensionPagesState {
  /** The pages mounted, in the order they were opened. */
  pages: readonly KeptPage[]
  /** The one on screen, if any. */
  shownKey: PanelKey | null
}

const NO_PAGES: readonly KeptPage[] = []

/**
 * The extension pages a host of the workbench pages has mounted. `active`:
 * the host shows the extension route. Draw them with {@link ExtensionPages}
 * in a place that stays mounted for as long as there are any.
 */
export function useExtensionPages(active: boolean): ExtensionPagesState {
  const enabled = useExtensionUiEnabled()
  const target = usePagePanel()
  const extensions = useExtensionsStore((state) => state.extensions)
  const shown = enabled && active ? target : null

  // Adjusted while rendering (React's "storing information from previous
  // renders"), so a page opened is mounted, and one left unmounted, in the
  // same commit.
  const [kept, setKept] = useState<readonly KeptPage[]>(NO_PAGES)
  const pages = enabled ? keepPages(kept, shown, extensions) : NO_PAGES
  if (pages !== kept) setKept(pages)

  return { pages, shownKey: shown?.view.key ?? null }
}

/** The pages of {@link useExtensionPages}, filling the nearest positioned
 *  ancestor: the one shown on screen, the others hidden in place. */
export function ExtensionPages({ pages, shownKey }: ExtensionPagesState) {
  return pages.map((page) => (
    <MountedPage
      key={page.key}
      panelKey={page.key}
      shown={page.key === shownKey}
    />
  ))
}

/** One page. It reads the window context itself: nothing follows it while
 *  no page is mounted. Memoised, so a host rendering for its own reasons
 *  does not render the pages. */
const MountedPage = memo(function MountedPage({
  panelKey,
  shown,
}: {
  panelKey: PanelKey
  shown: boolean
}) {
  const context = useExtensionPanelContext()
  return (
    <div
      data-extension-page={panelKey}
      className={cn(
        "absolute inset-0 flex min-h-0 flex-col",
        !shown && "invisible"
      )}
      inert={!shown || undefined}
    >
      {/* Its dialogs and drawers portal out of this wrapper: they hide with
          it (`overlay-host-hidden`). */}
      <OverlayHostHiddenProvider hidden={!shown}>
        <ExtensionPanelShownProvider shown={shown}>
          <ExtensionPanelHost
            panelKey={panelKey}
            placement="page"
            context={context}
            launchTarget
            className="min-h-0 flex-1"
          />
        </ExtensionPanelShownProvider>
      </OverlayHostHiddenProvider>
    </div>
  )
})

/** The route's own part: a note when there is no page to show. The page
 *  itself is drawn over it by the host ({@link ExtensionPages}). */
export function ExtensionPage() {
  const enabled = useExtensionUiEnabled()
  const route = useOptionalWorkbenchRoute()
  const entry = usePagePanel()

  const openConversations = route?.openConversations
  useEffect(() => {
    if (!enabled) openConversations?.()
  }, [enabled, openConversations])

  return enabled && !entry ? <PageUnavailable /> : null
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
