import {
  phoneSettingsSectionOf,
  type PhoneSettingsSectionId,
} from "@/components/settings/settings-catalog"
import type { WorkbenchRouteId } from "@/contexts/workbench-route-context"
import { MOBILE_UI_PATH } from "@/lib/mobile-ui"

/**
 * Where the phone UI is: one of the four tab roots (or the search in place of
 * the conversations' list), and at most one screen pushed above it — all of it
 * in the address's query, the only place a static export can keep it (plan
 * §2.3). A reload restores exactly these two layers.
 */

export const MOBILE_TABS = [
  "conversations",
  "assistant",
  "tasks",
  "settings",
] as const
export type MobileTab = (typeof MOBILE_TABS)[number]
const DEFAULT_MOBILE_TAB: MobileTab = "conversations"

/** Tabs an earlier phone UI had, and where their addresses land now: the
 *  conversation list's pins and filters moved into the inbox, the inbox was
 *  renamed to the conversations, and "me" to the settings. */
const RETIRED_TABS: ReadonlyMap<string, MobileTab> = new Map([
  ["sessions", "conversations"],
  ["inbox", "conversations"],
  ["me", "settings"],
])

function tabOf(value: string | null): MobileTab | null {
  if (value == null) return null
  return oneOf(MOBILE_TABS, value) ?? RETIRED_TABS.get(value) ?? null
}

/** The workbench pages a phone opens as a pushed screen. The conversations
 *  and the assistant are tabs, and so are the tasks. */
export const MOBILE_PAGE_ROUTES = [
  "automations",
  "forge",
  "tokenUsage",
  "usageLimits",
  "canvas",
  "harness",
  "extension",
] as const satisfies readonly WorkbenchRouteId[]
export type MobilePageRoute = (typeof MOBILE_PAGE_ROUTES)[number]

export type MobileView =
  | { v: "conv"; id: number }
  | { v: "new"; folderId: number | null; chat: boolean }
  /** An assistant's conversation (`null`: the primary's). */
  | { v: "bot"; id: number | null }
  | { v: "page"; route: MobilePageRoute; ext: string | null }
  | { v: "task-settings"; folderId: number | "global" }
  /** A Settings page (`settings-catalog`), on the Settings tab. `sub` is the
   *  page's own drill-down — an agent's details, a quick message's editor —
   *  passed through as it is; the page checks it. A drill-down is another
   *  history entry over the same screen, never a second screen. */
  | { v: "settings"; section: PhoneSettingsSectionId; sub: string | null }

export interface MobileLocation {
  tab: MobileTab
  view: MobileView | null
  /** The search has the place of the conversations' list — on the
   *  conversations tab alone. Not a screen of its own: a conversation opened
   *  from it goes over it (beside it, on a wide screen), and a back returns
   *  to it. */
  search?: boolean
}

function oneOf<T extends string>(
  list: readonly T[],
  value: string | null
): T | null {
  return value != null && (list as readonly string[]).includes(value)
    ? (value as T)
    : null
}

/** A positive integer id, or `null`. */
function idOf(value: string | null): number | null {
  if (value == null || !/^\d+$/.test(value)) return null
  const n = Number(value)
  return Number.isSafeInteger(n) && n > 0 ? n : null
}

function viewOf(params: URLSearchParams): MobileView | null {
  switch (params.get("v")) {
    case "new": {
      const chat = params.get("chat") === "1"
      const folderId = idOf(params.get("folderId"))
      if (!chat && folderId == null) return null
      return { v: "new", folderId: chat ? null : folderId, chat }
    }
    case "bot":
      return { v: "bot", id: idOf(params.get("id")) }
    // A conversation's "files & changes" was a screen of its own; it is a
    // drawer over the conversation now, which an old address lands on.
    case "files":
    case "conv": {
      const id = idOf(params.get("id"))
      return id == null ? null : { v: "conv", id }
    }
    case "page": {
      const route = oneOf(MOBILE_PAGE_ROUTES, params.get("route"))
      if (route == null) return null
      return { v: "page", route, ext: params.get("ext") || null }
    }
    case "task-settings": {
      const raw = params.get("folderId")
      if (raw === "global") return { v: "task-settings", folderId: "global" }
      const folderId = idOf(raw)
      return folderId == null ? null : { v: "task-settings", folderId }
    }
    case "settings": {
      // A page the phone leaves out or this window hides: the tab root.
      const section = phoneSettingsSectionOf(params.get("s"))
      if (section == null) return null
      return { v: "settings", section, sub: params.get("sub") || null }
    }
    default:
      return null
  }
}

/**
 * Read the phone UI's place from a query string. Anything not understood —
 * an unknown tab or view, a malformed id — falls back to the tab root, never
 * to an error: an address is something anyone can type.
 */
export function parseMobileLocation(search: string): MobileLocation {
  const params = new URLSearchParams(search)
  const location: MobileLocation = {
    tab:
      tabOf(params.get("tab")) ??
      // "Open the assistant" (`personal-agent-open`): its tab.
      (params.has(ASSISTANT_ENTRY_PARAM) ? "assistant" : DEFAULT_MOBILE_TAB),
    view:
      viewOf(params) ??
      // "Open in Codeg" for a Harness item (`harness-link`): its page.
      (params.get("v") == null && params.has(HARNESS_ENTRY_PARAM)
        ? { v: "page", route: "harness", ext: null }
        : null),
  }
  if (location.tab === "conversations" && params.get("search") === "1") {
    location.search = true
  }
  return location
}

/** Entry parameters another screen's bridge reads (and takes) off the
 *  address on mount; each also says where the phone UI opens. */
const ASSISTANT_ENTRY_PARAM = "pa"
const HARNESS_ENTRY_PARAM = "harness"

/** The parameters `mobileHref` writes for any location. */
const PLACE_PARAMS = [
  "tab",
  "search",
  "v",
  "id",
  "chat",
  "folderId",
  "t",
  "route",
  "ext",
  "s",
  "sub",
]

/**
 * The address the phone UI was opened on, with its place written out — the
 * tab and screen an entry parameter (`pa`, `harness`) stands for, say — and
 * every other parameter kept for whoever reads it. `null` when it already
 * says so. Written once, on arrival: the bridges then take their parameter
 * off the address, and what is left must still say where the phone UI is.
 */
export function explicitEntrySearch(search: string): string | null {
  const params = new URLSearchParams(search)
  const location = parseMobileLocation(search)
  const place = new URLSearchParams(mobileHref(location).split("?")[1])
  // A deep link's own `folderId` (with `conversationId`, no `v`) is not the
  // place's: keep it as it came.
  const keepFolderId = params.get("v") == null
  const rest = [...params].filter(
    ([key]) =>
      !PLACE_PARAMS.includes(key) || (key === "folderId" && keepFolderId)
  )
  const next = new URLSearchParams([...place, ...rest]).toString()
  return next === params.toString() ? null : `?${next}`
}

/** The address of `location`. Parameters other screens own (a deep link
 *  still waiting to be read, say) are not carried over. */
export function mobileHref(location: MobileLocation): string {
  const params = new URLSearchParams()
  params.set("tab", location.tab)
  if (location.search) params.set("search", "1")
  const view = location.view
  if (view) {
    params.set("v", view.v)
    switch (view.v) {
      case "conv":
        params.set("id", String(view.id))
        break
      case "new":
        if (view.chat) params.set("chat", "1")
        else if (view.folderId != null)
          params.set("folderId", String(view.folderId))
        break
      case "bot":
        if (view.id != null) params.set("id", String(view.id))
        break
      case "page":
        params.set("route", view.route)
        if (view.ext) params.set("ext", view.ext)
        break
      case "task-settings":
        params.set("folderId", String(view.folderId))
        break
      case "settings":
        params.set("s", view.section)
        if (view.sub) params.set("sub", view.sub)
        break
    }
  }
  return `${MOBILE_UI_PATH}?${params.toString()}`
}

/** The level above a Settings page's drill-down (`a/b` → `a` → its top);
 *  `null` for a screen with none above it but the tab. */
export function levelAboveOf(view: MobileView | null): MobileView | null {
  if (view?.v !== "settings" || view.sub === null) return null
  const slash = view.sub.lastIndexOf("/")
  return { ...view, sub: slash > 0 ? view.sub.slice(0, slash) : null }
}

export function sameMobileLocation(
  a: MobileLocation,
  b: MobileLocation
): boolean {
  return mobileHref(a) === mobileHref(b)
}
