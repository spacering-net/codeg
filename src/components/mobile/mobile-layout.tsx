"use client"

import { createContext, useContext, type ReactNode } from "react"

import { useMediaQuery } from "@/hooks/use-media-query"

import type { MobileLocation, MobileTab, MobileView } from "./mobile-location"

/**
 * How the touch UI (`/mobile`) lays itself out for the width it has:
 *
 * - `compact` (under 768px) — a phone: one column, a pushed screen over its
 *   tab, the tab bar along the bottom;
 * - `split` (768–1023px) — the tab's list and what it opened side by side,
 *   the tab bar floating at the list's foot;
 * - `wide` (1024px up) — the same, with the tabs on a rail at the start.
 *
 * The first break is where the desktop pieces the screens hold switch
 * between their phone and desktop shapes (`useIsMobile`), so the frame and
 * what is in it agree; the second is Tailwind's `lg`. Where the tabs go is
 * the one thing a status bar down the side changes, in any of the three
 * (`useSideStrip`).
 */
export type MobileLayout = "compact" | "split" | "wide"

const SPLIT_QUERY = "(min-width: 768px)"
const WIDE_QUERY = "(min-width: 1024px)"

/** The layout for the viewport — read by the shell alone, which hands it
 *  down (`useMobileLayout`). Before the page is in the browser, and where
 *  nothing matches, `compact`. */
export function useMobileLayoutQuery(): MobileLayout {
  const split = useMediaQuery(SPLIT_QUERY)
  const wide = useMediaQuery(WIDE_QUERY)
  return wide ? "wide" : split ? "split" : "compact"
}

const MobileLayoutContext = createContext<MobileLayout>("compact")

export function MobileLayoutProvider({
  layout,
  children,
}: {
  layout: MobileLayout
  children: ReactNode
}) {
  return (
    <MobileLayoutContext.Provider value={layout}>
      {children}
    </MobileLayoutContext.Provider>
  )
}

export function useMobileLayout(): MobileLayout {
  return useContext(MobileLayoutContext)
}

/** The tab a screen belongs to, when it is shown beside a tab's list: a
 *  conversation or a draft beside the conversations, an assistant beside
 *  the assistants, a page or a Settings page beside the settings, the task
 *  settings over the tasks. */
export function ownerTabOf(view: MobileView): MobileTab {
  switch (view.v) {
    case "conv":
    case "new":
      return "conversations"
    case "bot":
      return "assistant"
    case "page":
    case "settings":
      return "settings"
    case "task-settings":
      return "tasks"
  }
}

/**
 * The tab shown. On a phone, the address's — a screen pushed from one tab
 * stays above it. Side by side, the tab the screen belongs to, whatever tab
 * the address was on when it was pushed: a conversation is shown beside the
 * conversations. Derived, never written back, so a deep link, back and
 * forward and a turn of the device all land right as they are.
 */
export function effectiveTabOf(
  { tab, view }: MobileLocation,
  layout: MobileLayout
): MobileTab {
  if (layout === "compact" || view === null) return tab
  return ownerTabOf(view)
}

/** Asks the conversation on screen for its "files & changes" — the
 *  workspace's aux-panel shortcut, on a tablet's keyboard. */
export const MOBILE_TOGGLE_FILES_EVENT = "codeg:mobile-toggle-files"
