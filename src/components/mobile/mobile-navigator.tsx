"use client"

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
  type ReactNode,
} from "react"

import { leftoverBackDismissEntries } from "@/hooks/use-history-back-dismiss"
import { isConversationDeleted } from "@/stores/app-workspace-store"

import { effectiveTabOf, ownerTabOf, useMobileLayout } from "./mobile-layout"
import {
  explicitEntrySearch,
  mobileHref,
  parseMobileLocation,
  sameMobileLocation,
  type MobileLocation,
  type MobileTab,
  type MobileView,
} from "./mobile-location"

/**
 * The phone UI's stack, kept in the browser's own history so the Android back
 * key, the iOS edge swipe and the browser's back all walk it (plan §1.2).
 * Each entry this pushes carries its depth — how many screens above the first
 * entry it is — which is what tells "back" whether there is a screen of ours
 * to go back to: an address opened cold (a reload, a link) has depth 0, and
 * going back from it would leave the app, so "back" goes to the tab root in
 * place instead.
 */

const DEPTH_KEY = "codegMobileDepth"
/** Fired after this module moves the address itself: `pushState` and
 *  `replaceState` fire no event of their own. */
const NAV_EVENT = "codeg:mobile-nav"

function currentDepth(): number {
  const state: unknown = window.history.state
  if (state && typeof state === "object" && DEPTH_KEY in state) {
    const value = (state as Record<string, unknown>)[DEPTH_KEY]
    if (typeof value === "number" && Number.isInteger(value) && value > 0) {
      return value
    }
  }
  return 0
}

function subscribe(onChange: () => void): () => void {
  window.addEventListener("popstate", onChange)
  window.addEventListener(NAV_EVENT, onChange)
  return () => {
    window.removeEventListener("popstate", onChange)
    window.removeEventListener(NAV_EVENT, onChange)
  }
}

const readSearch = () => window.location.search
const serverSearch = () => ""

function currentLocation(): MobileLocation {
  return parseMobileLocation(window.location.search)
}

function go(location: MobileLocation, mode: "push" | "replace") {
  const href = mobileHref(location)
  if (mode === "push") {
    // A fresh state, not the current one spread: a layer's back-dismiss
    // entry (`useHistoryBackDismiss`) must not be carried onto a screen.
    window.history.pushState({ [DEPTH_KEY]: currentDepth() + 1 }, "", href)
  } else {
    window.history.replaceState({ [DEPTH_KEY]: currentDepth() }, "", href)
  }
  window.dispatchEvent(new Event(NAV_EVENT))
}

export interface MobileNavigator {
  location: MobileLocation
  /** Push `view` above the current tab root's stack. */
  push: (view: MobileView) => void
  /** Swap the top screen for `view` (`null`: the tab root). */
  replace: (view: MobileView | null) => void
  /** One screen back — to the tab root when there is no entry of ours. */
  back: () => void
  /** Show a tab's root — side by side, with what it showed last beside it.
   *  Tabs do not stack: a switch replaces the entry. */
  switchTab: (tab: MobileTab) => void
}

/** What a tab shows beside its list again when it is switched back to: a
 *  conversation, an assistant, a page. Not a draft or the task settings,
 *  whose addresses may no longer hold (a draft since sent, say) — the
 *  browser's history still has them. */
function restorable(view: MobileView): boolean {
  return view.v === "conv" || view.v === "bot" || view.v === "page"
}

const MobileNavigatorContext = createContext<MobileNavigator | null>(null)

export function MobileNavigatorProvider({ children }: { children: ReactNode }) {
  const search = useSyncExternalStore(subscribe, readSearch, serverSearch)
  const location = useMemo(() => parseMobileLocation(search), [search])

  // On arrival, the place the address means written into it — in a layout
  // effect, so before any bridge's passive effect takes its entry parameter
  // (`pa`, `harness`) off the address. The entry's history state is kept.
  useLayoutEffect(() => {
    const next = explicitEntrySearch(window.location.search)
    if (next === null) return
    const { pathname, hash } = window.location
    window.history.replaceState(
      window.history.state,
      "",
      `${pathname}${next}${hash}`
    )
    window.dispatchEvent(new Event(NAV_EVENT))
  }, [])

  const layout = useMobileLayout()
  // Side by side: what each tab showed last.
  const lastViews = useRef(new Map<MobileTab, MobileView>())
  useEffect(() => {
    const view = location.view
    if (view !== null && restorable(view))
      lastViews.current.set(ownerTabOf(view), view)
  }, [location])

  const push = useCallback((view: MobileView) => {
    const now = currentLocation()
    const next = { tab: now.tab, view }
    // The row of what is shown, tapped again: no entry that shows the same.
    if (sameMobileLocation(next, now)) return
    go(next, "push")
  }, [])
  const replace = useCallback((view: MobileView | null) => {
    go({ tab: currentLocation().tab, view }, "replace")
  }, [])
  const back = useCallback(() => {
    if (currentDepth() > 0) {
      // Over the entries closed layers left (a drawer closed with its ✕, not
      // with a back): a back onto one shows nothing, so this one tap would
      // take two.
      window.history.go(-(1 + leftoverBackDismissEntries()))
      return
    }
    go({ tab: currentLocation().tab, view: null }, "replace")
  }, [])
  const switchTab = useCallback(
    (tab: MobileTab) => {
      const now = currentLocation()
      if (layout === "compact") {
        if (now.tab === tab && now.view === null) return
        go({ tab, view: null }, "replace")
        return
      }
      // The tasks asked for (their tab, or a task opened from elsewhere):
      // their page, not the settings over it.
      if (tab === "tasks") {
        if (now.tab === "tasks" && now.view === null) return
        go({ tab, view: null }, "replace")
        return
      }
      // The tab shown already, its list and what is beside it: stays.
      if (effectiveTabOf(now, layout) === tab) return
      const last = lastViews.current.get(tab) ?? null
      const view =
        last?.v === "conv" && isConversationDeleted(last.id) ? null : last
      go({ tab, view }, "replace")
    },
    [layout]
  )

  const value = useMemo(
    () => ({ location, push, replace, back, switchTab }),
    [location, push, replace, back, switchTab]
  )
  return (
    <MobileNavigatorContext.Provider value={value}>
      {children}
    </MobileNavigatorContext.Provider>
  )
}

export function useMobileNavigator(): MobileNavigator {
  const ctx = useContext(MobileNavigatorContext)
  if (!ctx) {
    throw new Error(
      "useMobileNavigator must be used within MobileNavigatorProvider"
    )
  }
  return ctx
}
