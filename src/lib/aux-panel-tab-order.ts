"use client"

/**
 * The right sidebar's (aux panel's) tabs — Session Details, Files, Changes,
 * Commits, Automations, Tasks, Project Knowledge, Issues, Pull requests — and the order the user
 * dragged them into on the panel's vertical tab rail.
 *
 * Kept in localStorage next to the panel's own open/width state
 * (`workspace:right-sidebar`): it only shapes this device's UI and nothing on
 * the backend reads it. Like `mention-panel-prefs.ts`, every window keeps one
 * parsed copy and refreshes it from the native `storage` event, so a reorder
 * made in one workspace window shows up in every other one at once instead of
 * being undone by the next window to write.
 *
 * Extensions add tabs of their own (`ext:<instance>:<panel>`, plan §8.2,
 * deltas D47). Their keys are kept in the stored order like the built-in
 * tabs, and kept while the extension is away (disabled, reloading, or
 * installed on another backend this device also opens), so its place is
 * still there when it comes back. What the rail shows is the stored order
 * filtered to the extension tabs present now ({@link visibleAuxTabOrder});
 * a reorder made on that view is written back around the absent ones
 * ({@link mergeAuxTabOrder}).
 */

import { useSyncExternalStore } from "react"

import { isExtensionKey } from "@/lib/extensions/ids"

const ORDER_KEY = "workspace:right-sidebar-tab-order"

/**
 * Every aux-panel tab, in the built-in order.
 *
 * The last five are the project's own work, read off the folder the active
 * conversation belongs to: its automations, task board, knowledge, and
 * repository's issues and pull (merge) requests. They follow Commits, so a
 * rail stored before they existed keeps its own order and gains them as one
 * block right after Commits, wherever it was dragged to (see
 * `parseAuxTabOrder`).
 */
export const AUX_PANEL_TABS = [
  "session_details",
  "file_tree",
  "changes",
  "git_log",
  "automations",
  "tasks",
  "project_knowledge",
  "project_todo",
  "issues",
  "pull_requests",
] as const

/** A built-in tab. */
export type AuxPanelTab = (typeof AUX_PANEL_TABS)[number]

/** An extension's tab: its panel key, `ext:<instance>:<panel>`. */
export type ExtensionAuxTab = `ext:${string}`

/** Any tab: built-in or an extension's. */
export type AuxTabKey = AuxPanelTab | ExtensionAuxTab

/** Every built-in tab exactly once, plus the extension tabs placed so far
 *  (present or not), top to bottom. */
export type AuxTabOrder = readonly AuxTabKey[]

export const DEFAULT_AUX_TAB_ORDER: AuxTabOrder = AUX_PANEL_TABS

export function isAuxPanelTab(value: unknown): value is AuxPanelTab {
  return (
    typeof value === "string" &&
    (AUX_PANEL_TABS as readonly string[]).includes(value)
  )
}

/** Whether `value` is a well-formed extension tab key. */
export function isExtensionAuxTab(value: unknown): value is ExtensionAuxTab {
  return typeof value === "string" && isExtensionKey(value)
}

/** Whether `value` is a tab key, built-in or an extension's. */
export function isAuxTabKey(value: unknown): value is AuxTabKey {
  return isAuxPanelTab(value) || isExtensionAuxTab(value)
}

/**
 * Coerce a stored (or about-to-be-stored) value into a full permutation of
 * {@link AUX_PANEL_TABS} plus the extension tabs it places, whatever came in:
 *
 * - anything but an array reads as the built-in order;
 * - unknown entries and repeats are dropped (first occurrence wins); an
 *   extension tab (`ext:<instance>:<panel>`) is kept where it is, whether its
 *   extension is around or not;
 * - a tab the value doesn't list (one added after it was written) goes right
 *   after the nearest tab before it in the built-in order that the value does
 *   list, or first when there is none — so a new tab lands beside its
 *   neighbour instead of going missing from the rail.
 */
export function parseAuxTabOrder(raw: unknown): AuxTabOrder {
  if (!Array.isArray(raw)) return DEFAULT_AUX_TAB_ORDER
  const seen = new Set<AuxTabKey>()
  const order: AuxTabKey[] = []
  for (const entry of raw) {
    if (!isAuxTabKey(entry) || seen.has(entry)) continue
    seen.add(entry)
    order.push(entry)
  }
  // In built-in order, so a tab added here is a neighbour the next one finds.
  AUX_PANEL_TABS.forEach((tab, index) => {
    if (seen.has(tab)) return
    let at = 0
    for (let before = index - 1; before >= 0; before--) {
      const found = order.indexOf(AUX_PANEL_TABS[before])
      if (found >= 0) {
        at = found + 1
        break
      }
    }
    order.splice(at, 0, tab)
    seen.add(tab)
  })
  return order
}

/** Same tabs in the same order. */
export function sameAuxTabOrder(a: AuxTabOrder, b: AuxTabOrder): boolean {
  return a.length === b.length && a.every((tab, index) => tab === b[index])
}

/**
 * What the rail shows of `order`: every built-in tab, and the extension tabs
 * among `extensionTabs` (the ones contributed now) — in the stored order,
 * then the ones the order has not placed yet, last, in the order given. An
 * extension tab the order holds but `extensionTabs` lacks keeps its slot in
 * `order` and is just not shown. Hands back `order` itself when it holds no
 * extension tab and none is to be added.
 */
export function visibleAuxTabOrder(
  order: AuxTabOrder,
  extensionTabs: readonly string[]
): AuxTabOrder {
  if (extensionTabs.length === 0 && order.every(isAuxPanelTab)) return order
  const present = new Set<string>(extensionTabs)
  const shown: AuxTabKey[] = []
  const seen = new Set<string>()
  for (const tab of order) {
    if (!isAuxPanelTab(tab) && !present.has(tab)) continue
    shown.push(tab)
    seen.add(tab)
  }
  for (const tab of extensionTabs) {
    if (seen.has(tab) || !isExtensionAuxTab(tab)) continue
    shown.push(tab)
    seen.add(tab)
  }
  return shown
}

/**
 * Write `shown` (a reordered {@link visibleAuxTabOrder} view) back into the
 * full `stored` order: the slots of the shown tabs take them in their new
 * order, the tabs not shown (absent extensions) stay in their slots, and a
 * shown tab the stored order has no slot for yet goes last.
 */
export function mergeAuxTabOrder(
  stored: AuxTabOrder,
  shown: AuxTabOrder
): AuxTabOrder {
  const shownSet = new Set<AuxTabKey>(shown)
  const merged: AuxTabKey[] = []
  let next = 0
  for (const tab of stored) {
    if (!shownSet.has(tab)) {
      merged.push(tab)
    } else if (next < shown.length) {
      merged.push(shown[next])
      next += 1
    }
  }
  for (; next < shown.length; next += 1) merged.push(shown[next])
  return parseAuxTabOrder(merged)
}

/**
 * Move `tab` by `delta` slots (negative = up). A move that would fall off
 * either end — or names a tab that isn't in the order — returns the SAME array,
 * so a clamped nudge neither re-renders the rail nor rewrites storage.
 */
export function moveAuxTab(
  order: AuxTabOrder,
  tab: AuxTabKey,
  delta: number
): AuxTabOrder {
  const from = order.indexOf(tab)
  if (from < 0) return order
  const to = from + delta
  if (to < 0 || to >= order.length || to === from) return order
  const next = order.slice()
  next.splice(from, 1)
  next.splice(to, 0, tab)
  return next
}

/**
 * The stored order, or `undefined` when storage can't be read at all — which
 * is not the same as nothing stored, and must not read as the built-in order.
 * A value that is there but damaged does read as the built-in order.
 */
function readStoredOrder(): AuxTabOrder | undefined {
  let raw: string | null
  try {
    raw = localStorage.getItem(ORDER_KEY)
  } catch {
    return undefined
  }
  let parsed: unknown = null
  if (raw) {
    try {
      parsed = JSON.parse(raw)
    } catch {
      parsed = null
    }
  }
  return parseAuxTabOrder(parsed)
}

export function loadAuxTabOrder(): AuxTabOrder {
  if (typeof window === "undefined") return DEFAULT_AUX_TAB_ORDER
  return readStoredOrder() ?? DEFAULT_AUX_TAB_ORDER
}

// ── Shared snapshot ──
//
// One parsed copy per window, refreshed by a write here or in another window.
// Its identity changes only when the order does: the `storage` event also fires
// for every other key another window writes (drafts are saved as you type), and
// a fresh array per event would re-render the rail for nothing.

let snapshot: AuxTabOrder | null = null
const listeners = new Set<() => void>()
let windowBound = false

function publish(next: AuxTabOrder): void {
  if (snapshot && sameAuxTabOrder(snapshot, next)) return
  snapshot = next
  for (const listener of listeners) listener()
}

function refresh(): void {
  // Read the store as it is now rather than trusting the event's `newValue`:
  // `storage` events are queued, so one can describe a write that a later one
  // has already replaced.
  const next = readStoredOrder()
  // Unreadable: keep what this window shows rather than resetting it.
  if (next === undefined) return
  publish(next)
}

function bindWindow(): void {
  if (windowBound || typeof window === "undefined") return
  windowBound = true
  window.addEventListener("storage", (event) => {
    // `key === null` is a wholesale `localStorage.clear()` elsewhere.
    if (event.key !== null && event.key !== ORDER_KEY) return
    refresh()
  })
}

/**
 * Persist `order` (normalized first, so a stored value is always well-formed)
 * and show it in this window. Dragging back to the built-in order drops the
 * stored value instead of writing it, so a later change to the built-in order
 * still reaches everyone whose rail matches it. A write storage refuses (full,
 * or disabled) still holds in this window — it is published from the value,
 * not read back from storage, which would only undo it.
 */
export function saveAuxTabOrder(order: AuxTabOrder): void {
  if (typeof window === "undefined") return
  bindWindow()
  const next = parseAuxTabOrder(order)
  try {
    if (sameAuxTabOrder(next, DEFAULT_AUX_TAB_ORDER)) {
      localStorage.removeItem(ORDER_KEY)
    } else {
      localStorage.setItem(ORDER_KEY, JSON.stringify(next))
    }
  } catch {
    /* kept in this window only, see above */
  }
  // Other windows hear the native `storage` event; it never fires in the
  // window that wrote.
  publish(next)
}

/** The current order; the identity only changes when the order does. */
export function getAuxTabOrder(): AuxTabOrder {
  // Reading is enough to start tracking changes, so a copy taken before the
  // first subscriber arrived can't go stale.
  bindWindow()
  if (typeof window === "undefined") return DEFAULT_AUX_TAB_ORDER
  snapshot ??= loadAuxTabOrder()
  return snapshot
}

/** Subscribe to order changes from this window or any other. */
export function subscribeAuxTabOrder(onChange: () => void): () => void {
  bindWindow()
  listeners.add(onChange)
  return () => {
    listeners.delete(onChange)
  }
}

/**
 * Stable pre-hydration value. The exported HTML is built without a browser, so
 * the first pass renders the built-in order and the stored one swaps in once
 * hydrated.
 */
function getServerAuxTabOrder(): AuxTabOrder {
  return DEFAULT_AUX_TAB_ORDER
}

/** Reactive read of the tab order; live across windows. */
export function useAuxTabOrder(): AuxTabOrder {
  return useSyncExternalStore(
    subscribeAuxTabOrder,
    getAuxTabOrder,
    getServerAuxTabOrder
  )
}

/** Test seam: forget the parsed copy so the next read hits storage. */
export function resetAuxTabOrderCacheForTests(): void {
  snapshot = null
}
