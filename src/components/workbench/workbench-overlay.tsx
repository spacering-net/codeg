"use client"

/**
 * The full-page routes over the conversation surface of the `/workspace`
 * layout (which keeps that surface mounted, hidden, under them): the title
 * strip and the active route's page, one version for the desktop workspace
 * (an island on the canvas) and one for its narrow layout.
 *
 * Nothing is mounted on the conversations — unless an extension keeps its
 * pages alive (`../extensions/extension-page`): their frames live here, in
 * one place whatever the route, so the overlay then stays, `invisible` +
 * `inert`, with nothing in it but them.
 */

import { ChromeReserve } from "@/components/layout/chrome-reserve"
import { IslandSeam } from "@/components/layout/island-seam"
import {
  ExtensionPages,
  useExtensionPages,
} from "@/components/extensions/extension-page"
import {
  WorkbenchRoutePage,
  WorkbenchRouteStrip,
  useHasWorkbenchRouteStrip,
} from "@/components/workbench/workbench-content"
import { WorkbenchTitleAsTab } from "@/components/workbench/workbench-page-title"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { cn } from "@/lib/utils"

/** `leftCornerWidth`: the room the window's fixed left corner takes. */
export function WorkbenchOverlay({
  leftCornerWidth,
}: {
  leftCornerWidth: number
}) {
  const { routeId, isConversations } = useWorkbenchRoute()
  const extensionPages = useExtensionPages(routeId === "extension")
  if (isConversations && extensionPages.pages.length === 0) return null
  return (
    // The canvas, as around the conversation it covers (transparent under a
    // workspace background image — the conversation beneath is `invisible`,
    // so nothing else paints through): the window-chrome strip on it, the
    // page one island below.
    <div
      className={cn(
        "absolute inset-0 z-40 flex flex-col bg-canvas ws-transparent-bg",
        isConversations && "invisible"
      )}
      inert={isConversations || undefined}
    >
      <WorkbenchTitleAsTab>
        {/* Window-chrome strip: reserves the fixed corner overlays' h-10
            band, seats the active route's title on the island as a tab (its
            × goes back to the conversations), and keeps the empty middle as
            a window-drag region. Its left reserve slides with the sidebar
            like the tab strips' do. */}
        <div className="island-strip flex h-10 shrink-0 items-stretch">
          {isConversations ? null : (
            <>
              <ChromeReserve width={leftCornerWidth} />
              <WorkbenchRouteStrip />
              <div data-tauri-drag-region className="h-full min-w-0 flex-1" />
              <IslandSeam />
            </>
          )}
        </div>
        <div
          className="island-bg relative min-h-0 flex-1 overflow-hidden rounded-xl"
          data-island=""
        >
          <WorkbenchRoutePage />
          <ExtensionPages {...extensionPages} />
        </div>
      </WorkbenchTitleAsTab>
    </div>
  )
}

export function NarrowWorkbenchOverlay() {
  const { routeId, isConversations } = useWorkbenchRoute()
  const hasRouteStrip = useHasWorkbenchRouteStrip()
  const extensionPages = useExtensionPages(routeId === "extension")
  if (isConversations && extensionPages.pages.length === 0) return null
  return (
    // Same canvas as the desktop overlay: conversation-identical background
    // (opaque normally, transparent under a workspace background image).
    <div
      className={cn(
        "absolute inset-0 z-40 flex flex-col bg-background ws-transparent-bg",
        isConversations && "invisible"
      )}
      inert={isConversations || undefined}
    >
      {/* Its room stays while hidden: the kept pages keep their size. */}
      {hasRouteStrip || isConversations ? (
        <div className="flex h-10 shrink-0 items-stretch border-b border-border/50 ws-chrome-border">
          <WorkbenchRouteStrip />
          <div className="min-w-0 flex-1" />
        </div>
      ) : null}
      <div className="relative min-h-0 flex-1">
        <WorkbenchRoutePage />
        <ExtensionPages {...extensionPages} />
      </div>
    </div>
  )
}
