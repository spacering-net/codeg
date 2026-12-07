"use client"

import { useCallback } from "react"

import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useOptionalWorkspaceActions } from "@/contexts/workspace-context"
import { browserListTabs } from "@/lib/browser/browser-api"
import { browserDrawerPage } from "@/lib/browser/browser-drawer-page"
import { requestBrowserAddressFocus } from "@/lib/browser/browser-address-focus"
import { BLANK_PAGE_URL } from "@/lib/browser/browser-url"
import { useBrowserCapabilities } from "@/lib/browser/use-browser-capabilities"
import { browserTabBackendId } from "@/lib/file-tab-id"

/**
 * Where a web page can be put on screen from the surface that asks.
 *
 * `"tab"` — the workspace's file column, next to the files (the conversations
 * route, where that column is the thing on the right).
 * `"drawer"` — the transcript's side panel (every full-page route: the
 * assistant page paints over the file column, so a tab there would open
 * somewhere nobody can see).
 *
 * Null means neither: no browser here (web mode), no workspace, no transcript.
 */
export type BrowserSurfacePlacement = "tab" | "drawer" | null

/**
 * The whole "which surface" policy, as one pure function, so the rule can be
 * tested without mounting a workspace, and so every button answers it the same
 * way. A drawer the surface does not have is not a placement — falling back to
 * "tab" from a full-page route would open off screen, which is exactly the bug
 * this hook exists to prevent.
 */
export function decideBrowserSurface(input: {
  /** `useBrowserCapabilities().available`. */
  available: boolean
  /** The workbench is showing the conversations (file column on screen). */
  conversations: boolean
  /** `openBrowserTab` exists — i.e. we are inside a workspace at all. */
  workspaceTab: boolean
  /** This surface has a transcript side panel to open a page into. */
  drawer: boolean
  /** The caller insists on one placement (e.g. "always the drawer here"). */
  prefer?: Exclude<BrowserSurfacePlacement, null>
}): BrowserSurfacePlacement {
  if (!input.available) return null
  if (input.prefer === "tab") return input.workspaceTab ? "tab" : null
  if (input.prefer === "drawer") return input.drawer ? "drawer" : null
  if (input.conversations && input.workspaceTab) return "tab"
  if (input.drawer) return "drawer"
  if (input.workspaceTab) return "tab"
  return null
}

/** How long a freshly opened page gets to become a surface we can act on. */
const PAGE_READY_TIMEOUT_MS = 12_000
const PAGE_READY_POLL_MS = 120

export interface BrowserSurfaceApi {
  /** The built-in browser can run in this app right now. */
  available: boolean
  /** Where `openPage` would put it, or null when it cannot go anywhere. */
  placement: BrowserSurfacePlacement
  /**
   * Put a page on screen on this surface. Returns the workspace tab id it
   * opened (null when it went to the drawer, or nowhere).
   */
  openPage: (
    url?: string,
    options?: { prefer?: "tab" | "drawer" }
  ) => string | null
  /**
   * Act on a live page from here: opens one if this surface has none, waits for
   * its surface to exist, and hands back the backend tab id to pass to
   * `browserPickElement` / `browserPageCapture` / `browserPageConsole`.
   *
   * `find` picks which page to act on when the workspace has some already:
   * by default the one on screen.
   */
  withLivePage: (
    action: (backendTabId: string) => Promise<unknown> | unknown,
    options?: { url?: string; prefer?: "tab" | "drawer"; timeoutMs?: number }
  ) => Promise<boolean>
  /**
   * Put the caret in a page's address bar from here — ⌘L's whole meaning. A
   * page already open is brought on screen first (`openPage` activates the tab
   * showing that URL rather than making a second one), because a bar that is
   * not laid out has nothing to focus.
   */
  focusAddressBar: () => Promise<boolean>
}

/**
 * One answer to "where does the browser go from here, and how do I act on it",
 * so the composer, the command dialog, the empty file column and the drawer
 * stop inventing their own.
 */
export function useBrowserSurface(): BrowserSurfaceApi {
  const capabilities = useBrowserCapabilities()
  const route = useOptionalWorkbenchRoute()
  const actions = useOptionalWorkspaceActions()
  const viewer = useSessionViewerHost()

  const available = capabilities?.available ?? false
  const conversations = route?.isConversations ?? false
  const openBrowserTab = actions?.openBrowserTab ?? null

  const placement = decideBrowserSurface({
    available,
    conversations,
    workspaceTab: openBrowserTab !== null,
    drawer: viewer !== null,
  })

  const openPage = useCallback(
    (url: string = BLANK_PAGE_URL, options?: { prefer?: "tab" | "drawer" }) => {
      const where = decideBrowserSurface({
        available,
        conversations,
        workspaceTab: openBrowserTab !== null,
        drawer: viewer !== null,
        prefer: options?.prefer,
      })
      if (where === "tab" && openBrowserTab) {
        // The file column only exists on the conversations route; coming from
        // anywhere else, return there first or the tab opens off screen.
        route?.openConversations()
        return openBrowserTab(url, { activate: true })
      }
      if (where === "drawer" && viewer) {
        viewer.open({ kind: "browser", url: url ?? BLANK_PAGE_URL })
        return null
      }
      return null
    },
    [available, conversations, openBrowserTab, route, viewer]
  )

  const withLivePage = useCallback<BrowserSurfaceApi["withLivePage"]>(
    async (action, options) => {
      const where = decideBrowserSurface({
        available,
        conversations,
        workspaceTab: openBrowserTab !== null,
        drawer: viewer !== null,
        prefer: options?.prefer,
      })
      if (!where) return false

      // The popup is drawn over whatever the route decided, so a page it is
      // showing IS the page the person is looking at. On the assistant page the
      // route still answers "conversations" — the file column is there, under
      // the assistant — and a pick armed on that column's tab landed in a page
      // nobody could see: the highlight appeared behind the assistant and the
      // click that followed went to the chat instead.
      const drawn = shownDrawerTabId()
      if (drawn) {
        await action(drawn)
        return true
      }

      // The drawer is the whole of this surface's browser: the page the popup
      // draws is the page to act on. Armed on "some live tab" instead, a pick
      // from a full-page route landed on a tab the file column holds off
      // screen — the picker waited on a page nobody could see.
      if (where === "drawer") {
        let backendTabId = shownDrawerTabId()
        if (!backendTabId) {
          openPage(options?.url, { prefer: "drawer" })
          backendTabId = await waitForDrawerTab(
            options?.timeoutMs ?? PAGE_READY_TIMEOUT_MS
          )
        }
        if (!backendTabId) return false
        await action(backendTabId)
        return true
      }

      // A page already on screen is the page the person is looking at.
      const ready = await onScreenBrowserTabId().catch(() => null)
      if (ready) {
        await action(ready)
        return true
      }

      openPage(options?.url, options && { prefer: where })
      const opened = await waitForBrowserTab(
        options?.timeoutMs ?? PAGE_READY_TIMEOUT_MS
      )
      if (!opened) return false
      await action(opened)
      return true
    },
    [available, conversations, openBrowserTab, openPage, viewer]
  )

  const focusAddressBar = useCallback(async () => {
    if (!placement) return false
    const tabs = await browserListTabs().catch(() => [])
    const live = tabs.find((tab) => tab.url && !tab.loading) ?? tabs[0]
    // A page that is already open is re-opened by its own URL: the one-tab-per-
    // URL rule activates it in place, which is what puts a bar on screen.
    openPage(live?.url ? live.url : BLANK_PAGE_URL)
    // The bar mounts with the tab, a couple of frames later; the ask has to
    // arrive after it is laid out, or it lands on nothing.
    await afterPaint()
    return requestBrowserAddressFocus()
  }, [openPage, placement])

  return { available, placement, openPage, withLivePage, focusAddressBar }
}

/** One frame past the commit, so a tab opened in the same turn has painted. */
async function afterPaint(): Promise<void> {
  await new Promise<void>((resolve) => {
    if (typeof requestAnimationFrame !== "function") {
      setTimeout(resolve, 0)
      return
    }
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
  })
}

/**
 * The backend tab id of a browser page that already exists, preferring one
 * whose surface is up. Read through the same list the events bridge keeps, so a
 * page opened a moment ago in another surface still counts.
 */
async function onScreenBrowserTabId(): Promise<string | null> {
  const tabs = await browserListTabs()
  if (tabs.length === 0) return null
  const live = tabs.find((tab) => !tab.loading || tab.url !== "")
  return (live ?? tabs[0]).tabId
}

/** The backend id of the page the popup is drawing, once its surface exists. */
function shownDrawerTabId(): string | null {
  const page = browserDrawerPage()
  return page ? browserTabBackendId(page.workspaceTabId) : null
}

/** Wait for the popup to draw a page, then for that page's surface to exist. */
async function waitForDrawerTab(timeoutMs: number): Promise<string | null> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, PAGE_READY_POLL_MS))
    const id = shownDrawerTabId()
    if (!id) continue
    const tabs = await browserListTabs().catch(() => [])
    if (tabs.some((tab) => tab.tabId === id)) return id
  }
  return null
}

async function waitForBrowserTab(timeoutMs: number): Promise<string | null> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, PAGE_READY_POLL_MS))
    const id = await onScreenBrowserTabId().catch(() => null)
    if (id) return id
  }
  return null
}
