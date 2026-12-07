"use client"

import { useEffect } from "react"
import { useTranslations } from "next-intl"
import { PanelRightOpen } from "lucide-react"

import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useWorkspaceActions } from "@/contexts/workspace-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { setBrowserDrawerPage } from "@/lib/browser/browser-drawer-page"

import { NativeSurfaceBesideRoute } from "./browser-surface-host"
import { BrowserTabView } from "./browser-tab-view"
import { useBrowserPageTab } from "./use-browser-page-tab"

/**
 * The built-in browser inside the transcript's side panel — where an http(s)
 * link lands when a full-page route (task board, canvas, forge) covers the
 * file column. Underneath it is the same workspace browser tab: the drawer
 * opens (or re-uses) the tab record without activating the file column, shows
 * its view here, and "open in workspace" leads back to the column.
 */

export function BrowserViewerDrawer({
  url,
  remote = false,
  open,
  onOpenChange,
}: {
  url: string
  /** An address on the remote codeg host (`BrowserTabSeed.remote`). */
  remote?: boolean
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const t = useTranslations("Browser.drawer")
  // The drawer is a state toggle, not a route: without a history entry behind
  // it, the back gesture unloads the whole page instead of closing the panel.
  useHistoryBackDismiss(open, () => onOpenChange(false))
  return (
    <Drawer open={open} onOpenChange={onOpenChange} swipeDirection="right">
      <DrawerContent
        closeButtonClassName="top-2.5 right-3"
        className={SIDE_PANEL_CONTENT_CLASS}
        nativeSurfaceHost
      >
        <DrawerTitle className="sr-only">{t("title")}</DrawerTitle>
        <DrawerDescription className="sr-only">
          {t("description")}
        </DrawerDescription>
        {open ? (
          // Keyed by URL: a drawer handed another address starts a fresh
          // body, so the record it remembered for the old one never shows
          // under the new header.
          <BrowserViewerBody
            key={url}
            url={url}
            remote={remote}
            onOpenChange={onOpenChange}
          />
        ) : null}
      </DrawerContent>
    </Drawer>
  )
}

function BrowserViewerBody({
  url,
  remote,
  onOpenChange,
}: {
  url: string
  remote: boolean
  onOpenChange: (open: boolean) => void
}) {
  const t = useTranslations("Browser.drawer")
  const { switchFileTab } = useWorkspaceActions()
  const route = useOptionalWorkbenchRoute()
  const { tab, tabId } = useBrowserPageTab(url, remote)

  // The popup is the only surface a page opened from a full-page route is
  // drawn on, so it says which page that is: the composer's "pick an element"
  // arms on THIS page rather than on a tab the file column holds off screen.
  useEffect(() => {
    setBrowserDrawerPage(tabId ? { url, workspaceTabId: tabId } : null)
    return () => setBrowserDrawerPage(null)
  }, [tabId, url])

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border/60 px-3 pr-12 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">{url}</span>
        {route && tabId ? (
          <button
            type="button"
            className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-border px-2 text-xs text-foreground hover:bg-primary/8"
            onClick={() => {
              route.openConversations()
              switchFileTab(tabId)
              onOpenChange(false)
            }}
          >
            <PanelRightOpen className="h-3.5 w-3.5" />
            {t("openInWorkspace")}
          </button>
        ) : null}
      </div>
      <div className="min-h-0 flex-1">
        {tab ? (
          // Over whatever route is up: the page shows here even when the
          // file column it would otherwise live in is hidden under a
          // full-page route.
          <NativeSurfaceBesideRoute.Provider value={true}>
            <BrowserTabView key={tab.id} tab={tab} />
          </NativeSurfaceBesideRoute.Provider>
        ) : (
          <div className="flex h-full items-center justify-center px-6 text-center text-sm text-muted-foreground">
            {t("cannotOpen")}
          </div>
        )}
      </div>
    </div>
  )
}
