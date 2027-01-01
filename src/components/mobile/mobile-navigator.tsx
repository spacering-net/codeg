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

import {
  backDismissLayerOpen,
  leftoverBackDismissEntries,
} from "@/hooks/use-history-back-dismiss"
import { isConversationDeleted } from "@/stores/app-workspace-store"

import { effectiveTabOf, ownerTabOf, useMobileLayout } from "./mobile-layout"
import {
  explicitEntrySearch,
  levelAboveOf,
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
 * going back from it would leave the app, so "back" goes to the level above
 * (a Settings page's drill-down) or the tab root in place instead.
 */

const DEPTH_KEY = "codegMobileDepth"
/** Fired after this module moves the address itself: `pushState` and
 *  `replaceState` fire no event of their own. */
const NAV_EVENT = "codeg:mobile-nav"
/** The iOS app's swipe back where the browser's own does not fit: over a
 *  layer (a drawer) or what a closed one left in the history, and on a screen
 *  with no entry of ours below. Sent by the app (`SwipeBack.swift`), which
 *  goes back itself when the page does not take it. */
const NATIVE_BACK_EVENT = "codeg:native-back"

/** How many screens above the first entry the current one is: a push goes one
 *  up, a replace stays. */
export function mobileEntryDepth(): number {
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
    window.history.pushState({ [DEPTH_KEY]: mobileEntryDepth() + 1 }, "", href)
  } else {
    // The same entry, so its state is kept and only the depth rewritten: a
    // closed layer's leftover marker on it (`useHistoryBackDismiss`) must
    // survive, or a back over it would land on the replaced screen's entry
    // below — a draft since sent, opened afresh.
    const prev: unknown = window.history.state
    window.history.replaceState(
      {
        ...(prev && typeof prev === "object" ? prev : {}),
        [DEPTH_KEY]: mobileEntryDepth(),
      },
      "",
      href
    )
  }
  window.dispatchEvent(new Event(NAV_EVENT))
}

export interface MobileNavigator {
  location: MobileLocation
  /** Push `view` above the current tab root's stack. */
  push: (view: MobileView) => void
  /** Swap the top screen for `view` (`null`: the tab root). */
  replace: (view: MobileView | null) => void
  /** One screen back — when there is no entry of ours, to the level above
   *  in a Settings page's drill-down, else to the tab root (or the search the
   *  screen was opened from, and from the search to the list). */
  back: () => void
  /** Put the search in the place of the conversations' list; side by side,
   *  the screen beside it stays. */
  openSearch: () => void
  /** Put the list back in its place, the screen beside it left as it is. */
  closeSearch: () => void
  /** Show a tab's root — side by side, with what it showed last beside it.
   *  Tabs do not stack: a switch replaces the entry. */
  switchTab: (tab: MobileTab) => void
}

/** What a tab shows beside its list again when it is switched back to: a
 *  conversation, an assistant, a page, a Settings page (with its drill-down
 *  — the page checks it, and falls back to its list). Not a draft or the
 *  task settings, whose addresses may no longer hold (a draft since sent,
 *  say) — the browser's history still has them. */
function restorable(view: MobileView): boolean {
  return (
    view.v === "conv" ||
    view.v === "bot" ||
    view.v === "page" ||
    view.v === "settings"
  )
}

/** The navigator's moves, without the place. */
export type MobileNavActions = Omit<MobileNavigator, "location">

const MobileNavigatorContext = createContext<MobileNavigator | null>(null)
const MobileNavActionsContext = createContext<MobileNavActions | null>(null)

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

  // Closed beside a conversation, the search leaves the entry it was opened as
  // below that one. A back onto it finds the list: its words are gone.
  const searching = useRef(false)
  useEffect(() => {
    searching.current = location.search === true
  }, [location])
  useEffect(() => {
    const onPop = () => {
      const now = currentLocation()
      if (now.search && !searching.current) {
        go({ ...now, search: false }, "replace")
      }
    }
    // Before the listener that renders the entry, and so moves the ref on.
    window.addEventListener("popstate", onPop, { capture: true })
    return () =>
      window.removeEventListener("popstate", onPop, { capture: true })
  }, [])

  const push = useCallback((view: MobileView) => {
    const now = currentLocation()
    const next = { ...now, view }
    // The row of what is shown, tapped again: no entry that shows the same.
    if (sameMobileLocation(next, now)) return
    go(next, "push")
  }, [])
  const replace = useCallback((view: MobileView | null) => {
    go({ ...currentLocation(), view }, "replace")
  }, [])
  const back = useCallback(() => {
    const now = currentLocation()
    if (
      layout !== "compact" &&
      now.search &&
      now.view?.v === "conv" &&
      isConversationDeleted(now.view.id)
    ) {
      // Deleted beside the search, which stays: the entry below can be the
      // same conversation beside the list, from before the search was opened.
      go({ ...now, view: null }, "replace")
      return
    }
    if (mobileEntryDepth() > 0) {
      // Over the entries closed layers left (a drawer closed with its ✕, not
      // with a back): a back onto one shows nothing, so this one tap would
      // take two.
      window.history.go(-(1 + leftoverBackDismissEntries()))
      return
    }
    const goUp = () => {
      const { tab, view, search } = currentLocation()
      // On a wide screen a page's levels are side by side: back leaves it.
      const above = layout === "wide" ? null : levelAboveOf(view)
      // The search goes last, after the screen opened from it.
      go({ tab, view: above, search: search && view !== null }, "replace")
    }
    const leftover = leftoverBackDismissEntries()
    if (leftover === 0) {
      goUp()
      return
    }
    // The screen's own entry, below what closed layers left on it: replacing
    // the top one alone would have the next back show the screen again.
    window.addEventListener("popstate", goUp, { once: true })
    window.history.go(-leftover)
  }, [layout])
  useEffect(() => {
    const onNativeBack = (event: Event) => {
      event.preventDefault()
      const { view, search } = currentLocation()
      if (backDismissLayerOpen()) window.history.back()
      else if (view !== null || search) back()
    }
    window.addEventListener(NATIVE_BACK_EVENT, onNativeBack)
    return () => window.removeEventListener(NATIVE_BACK_EVENT, onNativeBack)
  }, [back])
  // Where the search was opened: the entry below its own.
  const searchedFrom = useRef<MobileLocation | null>(null)
  const openSearch = useCallback(() => {
    const now = currentLocation()
    if (now.search) return
    searchedFrom.current = now
    go({ tab: "conversations", view: now.view, search: true }, "push")
  }, [])
  const closeSearch = useCallback(() => {
    const now = currentLocation()
    if (now.view !== null) {
      const left: MobileLocation = { ...now, search: false }
      const from = searchedFrom.current
      if (
        !from ||
        mobileEntryDepth() === 0 ||
        !sameMobileLocation(from, left)
      ) {
        go(left, "replace")
        return
      }
      // Beside the conversation it was opened beside: that is the entry below,
      // and a second one of it would take a back that shows nothing.
      const settle = () => {
        if (!sameMobileLocation(currentLocation(), left)) go(left, "replace")
      }
      window.addEventListener("popstate", settle, { once: true })
      window.history.go(-(1 + leftoverBackDismissEntries()))
      return
    }
    // Nothing beside it to keep: as any back. Side by side, one can lead to a
    // conversation opened before and gone from there since: the list is shown
    // with nothing beside it all the same.
    if (mobileEntryDepth() > 0) {
      const list: MobileLocation = { tab: "conversations", view: null }
      const settle = () => {
        if (!sameMobileLocation(currentLocation(), list)) go(list, "replace")
      }
      window.addEventListener("popstate", settle, { once: true })
    }
    back()
  }, [back])
  const switchTab = useCallback(
    (tab: MobileTab) => {
      const now = currentLocation()
      if (layout === "compact") {
        if (now.tab === tab && now.view === null && !now.search) return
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
      // The tab shown already, its list and what is beside it: stays — but
      // the search gives the list its place back.
      if (effectiveTabOf(now, layout) === tab) {
        if (now.search && tab === "conversations") closeSearch()
        return
      }
      const last = lastViews.current.get(tab) ?? null
      const view =
        last?.v === "conv" && isConversationDeleted(last.id) ? null : last
      go({ tab, view }, "replace")
    },
    [layout, closeSearch]
  )

  const actions = useMemo(
    () => ({ push, replace, back, openSearch, closeSearch, switchTab }),
    [push, replace, back, openSearch, closeSearch, switchTab]
  )
  const value = useMemo(() => ({ location, ...actions }), [location, actions])
  return (
    <MobileNavActionsContext.Provider value={actions}>
      <MobileNavigatorContext.Provider value={value}>
        {children}
      </MobileNavigatorContext.Provider>
    </MobileNavActionsContext.Provider>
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

/**
 * The navigator's moves alone: the same object across navigations (until the
 * layout changes), so a tab root kept mounted behind another tab (see
 * `MobileShell`) does not render again each time the place changes, as it
 * would through `useMobileNavigator`.
 */
export function useMobileNavActions(): MobileNavActions {
  const ctx = useContext(MobileNavActionsContext)
  if (!ctx) {
    throw new Error(
      "useMobileNavActions must be used within MobileNavigatorProvider"
    )
  }
  return ctx
}

/**
 * One thing about the place, read from the address: a component that reads
 * the place only through this renders again when that thing changes, not on
 * every navigation. `select` must return a primitive (or a value that is
 * `Object.is`-equal for the same address) — a fresh object each call would
 * never settle.
 */
export function useMobileLocationSelect<T>(
  select: (location: MobileLocation) => T
): T {
  return useSyncExternalStore(
    subscribe,
    () => select(currentLocation()),
    () => select(parseMobileLocation(serverSearch()))
  )
}
