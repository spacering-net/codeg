"use client"

/**
 * The workspace browser tab behind a page that is shown somewhere other than
 * the file column — the transcript's side panel, and the assistant page's own
 * panel.
 *
 * Both surfaces want the same three things: open (or re-use) the tab record
 * WITHOUT activating the file column, remember WHICH record that was, and keep
 * following it as it changes. Only the furniture around it differs, so the
 * answering lives here once.
 */

import { useEffect, useState, useSyncExternalStore } from "react"

import {
  useWorkspaceActions,
  useWorkspaceFileTabs,
  type BrowserWorkspaceTab,
} from "@/contexts/workspace-context"
import { normalizeUrlForDedupe } from "@/lib/browser/browser-url"
import {
  DEFAULT_BROWSER_PROFILE_ID,
  browserProfileExists,
  useBrowserPrefs,
} from "@/lib/browser/browser-prefs"

// Which workspace record each mounted surface opened: keyed by the surface
// instance, so two of them on one page cannot redirect each other, and
// forgotten when the surface unmounts. Module-level because the value is
// written from an effect and read while rendering, which neither state nor a
// ref may do here. `null` = the open was refused (no record); absent = not
// resolved yet.
const openedTabs = new Map<number, string | null>()
const openedListeners = new Set<() => void>()
let nextSurfaceKey = 0

function subscribeOpened(listener: () => void): () => void {
  openedListeners.add(listener)
  return () => {
    openedListeners.delete(listener)
  }
}

function rememberOpened(key: number, id: string | null): void {
  if (openedTabs.has(key) && openedTabs.get(key) === id) return
  openedTabs.set(key, id)
  for (const listener of [...openedListeners]) listener()
}

function forgetOpened(key: number): void {
  if (!openedTabs.delete(key)) return
  for (const listener of [...openedListeners]) listener()
}

export interface BrowserPageTab {
  /** The browser tab to draw, once the open has resolved. */
  tab: BrowserWorkspaceTab | undefined
  /** Its id, for a caller that offers actions on it. */
  tabId: string | null
}

/**
 * The browser tab to draw for `url`.
 *
 * `url` is a key: a different address is a different surface, so callers give
 * this hook a remount-per-address (the panel renders one per URL). `panel`
 * marks a page that belongs to the panel it is drawn in rather than to the
 * workspace's own tab bar.
 */
export function useBrowserPageTab(
  url: string,
  remote: boolean,
  panel = false
): BrowserPageTab {
  const { openBrowserTab } = useWorkspaceActions()
  const { fileTabs: visibleFileTabs, allFileTabs } = useWorkspaceFileTabs()
  const fileTabs = allFileTabs ?? visibleFileTabs

  const [surfaceKey] = useState(() => {
    nextSurfaceKey += 1
    return nextSurfaceKey
  })
  useEffect(() => {
    rememberOpened(
      surfaceKey,
      openBrowserTab(url, {
        activate: false,
        ...(remote ? { remote } : {}),
        ...(panel ? { panel } : {}),
      })
    )
  }, [surfaceKey, openBrowserTab, panel, remote, url])
  useEffect(() => () => forgetOpened(surfaceKey), [surfaceKey])
  const opened = useSyncExternalStore(
    subscribeOpened,
    () =>
      openedTabs.has(surfaceKey)
        ? (openedTabs.get(surfaceKey) ?? null)
        : undefined,
    () => undefined
  )

  // Only BEFORE the open has resolved (first paint) is the record found the
  // way `openBrowserTab` itself resolves an address with no opener: by URL in
  // the profile new tabs use. Once resolved, it is that record or nothing —
  // never a tab of another profile, not even after the record closes.
  const prefs = useBrowserPrefs()
  const wantedProfile =
    !remote && browserProfileExists(prefs, prefs.newTabProfile)
      ? prefs.newTabProfile
      : DEFAULT_BROWSER_PROFILE_ID
  const wanted = normalizeUrlForDedupe(url)
  const found =
    opened === undefined
      ? fileTabs.find(
          (it) =>
            it.kind === "browser" &&
            (it.browser.panel === true) === panel &&
            it.browser.profile === wantedProfile &&
            (it.browser.remote === true) === remote &&
            normalizeUrlForDedupe(it.browser.initialUrl) === wanted
        )
      : opened
        ? fileTabs.find((it) => it.id === opened)
        : undefined
  const tab = found?.kind === "browser" ? found : undefined
  return { tab, tabId: tab?.id ?? null }
}
