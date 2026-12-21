"use client"

import { useEffect, useRef } from "react"

import {
  subscribeWorkbenchRouteRequests,
  useOptionalWorkbenchRoute,
  type WorkbenchRouteId,
} from "@/contexts/workbench-route-context"
import { useExtensionsStore } from "@/stores/extensions-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"
import {
  subscribeConversationActivations,
  useTabStore,
} from "@/stores/tab-store"

import { draftViewOf } from "./conversation/mobile-conversation-host"
import {
  MOBILE_PAGE_ROUTES,
  parseMobileLocation,
  type MobileLocation,
  type MobilePageRoute,
  type MobileView,
} from "./mobile-location"
import { useMobileNavigator } from "./mobile-navigator"
import { showTodoTasks } from "./workbench/mobile-tasks-mode"

function isPageRoute(id: WorkbenchRouteId): id is MobilePageRoute {
  return (MOBILE_PAGE_ROUTES as readonly string[]).includes(id)
}

/** The workbench route for what the phone shows: the conversations under a
 *  conversation's screens, a page's own, the assistants and the tasks under
 *  their tabs, and "away" for the phone's own screens. */
function routeOfMobileLocation({
  tab,
  view,
}: MobileLocation): WorkbenchRouteId {
  if (view === null) {
    if (tab === "tasks") return "tasks"
    // The assistants' list is the phone's own: an assistant's page is its
    // conversation's screen.
    return "away"
  }
  if (view.v === "bot") return "personalAgent"
  if (view.v === "page") return view.route
  if (view.v === "task-settings") return "tasks"
  // A Settings page is the phone's own screen too.
  if (view.v === "settings") return "away"
  return "conversations"
}

/** Whether a view already shows the active tab. */
function showsTab(
  view: MobileView | null,
  tab: { conversationId: number | null }
): boolean {
  if (tab.conversationId == null) return view?.v === "new"
  return view?.v === "conv" && view.id === tab.conversationId
}

/**
 * The workbench route on the phone. The desktop's pages and components move
 * between "the conversations" and a full page through the route
 * (`setRoute`, `openConversations`) and the tab actions (`openTab`,
 * `switchTab`, "new conversation"); here each place is a screen on the
 * stack, so:
 *
 * - the route follows the address (`routeOfMobileLocation`) — what the
 *   conversation surfaces, the file links and the presence beat check to
 *   tell what is on screen;
 * - a page asked for is pushed, an assistant on its conversation's screen,
 *   the tasks are their tab;
 * - a conversation (or draft) a tab action brings forward is pushed, unless
 *   it is what is on screen already. Not one brought forward by closing the
 *   active tab: a conversation deleted from its screen goes back, one
 *   replaced by a new session is followed by the conversation host.
 *
 * "The conversations" asked for by the route alone opens nothing: on the
 * desktop that reveals the file column (a file opened beside — the phone's
 * file viewer comes up by itself) or leaves a page with nothing to show.
 */
export function MobileRouteBridge() {
  const route = useOptionalWorkbenchRoute()
  const nav = useMobileNavigator()
  const want = routeOfMobileLocation(nav.location)

  // The bridge's own `setRoute` is no request to follow.
  const syncing = useRef(false)
  const setRoute = route?.setRoute
  const routeId = route?.routeId
  useEffect(() => {
    if (!setRoute || routeId === want) return
    syncing.current = true
    try {
      setRoute(want)
    } finally {
      syncing.current = false
    }
  }, [setRoute, routeId, want])

  const { push, switchTab } = nav
  useEffect(
    () =>
      subscribeWorkbenchRouteRequests((id) => {
        if (syncing.current) return
        if (id === "personalAgent") {
          // The assistant asked for (`viewBot`), on its conversation's
          // screen — unless that is on screen already.
          const bot = usePersonalAgentUi.getState().viewBot
          const now = parseMobileLocation(window.location.search).view
          if (now?.v === "bot" && now.id === bot) return
          push({ v: "bot", id: bot })
          return
        }
        if (id === "tasks") {
          // A task asked for is a to-do task.
          showTodoTasks()
          switchTab("tasks")
          return
        }
        if (!isPageRoute(id)) return
        const ext =
          id === "extension" ? useExtensionsStore.getState().pageTarget : null
        const now = parseMobileLocation(window.location.search).view
        if (now?.v === "page" && now.route === id && now.ext === ext) return
        push({ v: "page", route: id, ext })
      }),
    [push, switchTab]
  )

  // Whether the last change of the active tab came from closing it.
  const closedActive = useRef(false)
  useEffect(
    () =>
      useTabStore.subscribe((state, prev) => {
        if (state.activeTabId === prev.activeTabId) return
        const was = prev.activeTabId
        if (was == null || state.rawTabs.some((tab) => tab.id === was)) return
        // Told in the same call (`closeTab` brings the next one forward
        // right after): not kept past it.
        closedActive.current = true
        queueMicrotask(() => {
          closedActive.current = false
        })
      }),
    []
  )
  useEffect(
    () =>
      subscribeConversationActivations(() => {
        const closed = closedActive.current
        closedActive.current = false
        if (closed) return
        // Out of the tab action (and whatever the caller does next).
        queueMicrotask(() => {
          const { tabs, activeTabId } = useTabStore.getState()
          const tab = tabs.find((x) => x.id === activeTabId)
          if (!tab) return
          const now = parseMobileLocation(window.location.search).view
          if (showsTab(now, tab)) return
          // The conversation on screen was closed under it (its load failed
          // and "new session" took its place): the host follows that.
          if (
            now?.v === "conv" &&
            !tabs.some((x) => x.conversationId === now.id)
          )
            return
          push(
            tab.conversationId != null
              ? { v: "conv", id: tab.conversationId }
              : draftViewOf(tab)
          )
        })
      }),
    [push]
  )

  return null
}
