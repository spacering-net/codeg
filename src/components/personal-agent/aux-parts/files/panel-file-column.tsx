"use client"

/**
 * The panel's column, when it is the workspace's.
 *
 * The assistant shows a web page beside the conversation, but it does not keep
 * a browser — or a tab bar, or a page host — of its own. The page it opens is a
 * browser tab of the workspace: the same record, the same session, the same
 * history. So this body is the workspace's file column, drawn the way a
 * session draws it: the strip of tabs first, then the body (`BrowserTabView`
 * brings its own toolbar, the address bar). Same components, same order, same
 * heights — a session's column is strip (40) + toolbar (40) + page, and so is
 * this one, only starting under the route's own title band.
 *
 * One bar per set of tabs: the strip is HERE, over the tabs it belongs to, not
 * copied into the page's window strip — a second bar over the same tabs left
 * the chips half a panel away from the page they switch, which read as two
 * different browsers.
 */

import { NativeSurfaceBesideRoute } from "@/components/browser/browser-surface-host"
import { FileWorkspacePanel } from "@/components/files/file-workspace-panel"
import { FileWorkspaceTabBar } from "@/components/files/file-workspace-tab-bar"

export function PanelFileColumn() {
  return (
    <div data-pa-browser className="flex h-full min-h-0 flex-col">
      {/* The column's strip, the workspace's own bar over the workspace's own
          tabs — `layout.tsx` draws it the same way above the same panel. No
          maximize: that toggle maximizes the file column, which this panel is
          not. */}
      <div className="flex h-10 shrink-0 items-stretch bg-muted ws-transparent-bg">
        <div className="flex min-w-0 flex-1 items-stretch">
          <FileWorkspaceTabBar controls={false} />
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-hidden">
        {/* The panel is a column of a full-page route, and the browser host
            decides whether to paint a page from the route it is in: every
            route but the conversation one hides the workspace's surfaces
            (`routeVisible` in browser-surface-host.tsx), which is right for
            the file column underneath and wrong for this copy, which IS the
            visible column. Same flag the drawer and the old panel set. */}
        <NativeSurfaceBesideRoute.Provider value={true}>
          <FileWorkspacePanel />
        </NativeSurfaceBesideRoute.Provider>
      </div>
    </div>
  )
}
