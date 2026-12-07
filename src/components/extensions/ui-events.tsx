"use client"

/**
 * The extension events that act on the window (plan deltas D61):
 *
 * - `extensions://open-panel` (`ui/openPanel`): open the panel as an aux tab
 *   (`workspace`) or as the `extension` page, in the placement it asks for
 *   or else its first one. A panel that is not contributed now, or not in
 *   that placement, is dropped. A request naming a folder is for the window
 *   showing that folder: every window hears it, the others drop it.
 * - `extensions://notify`: `notify/toast` as a toast in its tone;
 *   `notify/system` (only ever sent by a server backend: a desktop backend
 *   shows it itself) as a system notification in a desktop client, under
 *   Codeg's notification switch and "hide contents" setting (a toast when
 *   the switch is off), a toast in a browser, and a toast whenever the
 *   system one fails. Its `open`
 *   target is the toast's action.
 *
 * Mounted once per window next to `ExtensionsSync`. It acts through the
 * workbench route and the aux panel, so it has to be inside their providers
 * (see the U3 report); outside them an open-panel request is dropped.
 * Export name is final; no props.
 */

import { useEffect, useRef } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useOptionalAuxPanelContext } from "@/contexts/aux-panel-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { toErrorMessage } from "@/lib/app-error"
import { personalAgentConversationTarget } from "@/lib/api"
import { isExtensionAuxTab } from "@/lib/aux-panel-tab-order"
import { getDesktopNotificationPrefs } from "@/lib/desktop-notification-prefs"
import { onExtensionNotification, onOpenPanel } from "@/lib/extensions/api"
import { formatPanelKey } from "@/lib/extensions/ids"
import type {
  ExtensionNotification,
  InstanceId,
  NotifyTarget,
  OpenPanelRequest,
} from "@/lib/extensions/types.gen"
import { openInSystemBrowser } from "@/lib/link-open"
import { requestTasksFocus } from "@/lib/workbench-focus"
import { deliverSystemNotification } from "@/lib/notification"
import { isDesktop, type UnsubscribeFn } from "@/lib/transport"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { selectPanel, useExtensionsStore } from "@/stores/extensions-store"

import { useExtensionName, useExtensionUiEnabled } from "./use-extension-ui"

/** Only web pages open from a notification. */
const WEB_URL = /^https?:\/\//i

export function ExtensionUiEvents(): null {
  const enabled = useExtensionUiEnabled()
  const route = useOptionalWorkbenchRoute()
  const aux = useOptionalAuxPanelContext()
  const t = useTranslations("extensions.U3")
  const nameOf = useExtensionName()

  // The handlers read the latest values; the subscription stays put.
  const latestRef = useRef({ route, aux, t, nameOf })
  useEffect(() => {
    latestRef.current = { route, aux, t, nameOf }
  })

  useEffect(() => {
    if (!enabled) return
    let disposed = false
    const unsubscribers: UnsubscribeFn[] = []
    const keep = (subscription: Promise<UnsubscribeFn>, event: string) => {
      subscription
        .then((unsubscribe) => {
          if (disposed) unsubscribe()
          else unsubscribers.push(unsubscribe)
        })
        .catch((error: unknown) => {
          console.error(`[ExtensionUiEvents] subscribe ${event} failed:`, error)
        })
    }

    /** Open `request`'s panel; whether it was. */
    const openPanel = (request: OpenPanelRequest): boolean => {
      const current = latestRef.current
      const entry = selectPanel(
        useExtensionsStore.getState().extensions,
        request.key
      )
      if (!entry) {
        console.warn("[ExtensionUiEvents] no such panel now:", request.key)
        return false
      }
      const { placements } = entry.view.panel
      const placement = request.placement ?? placements[0]
      if (!placement || !placements.includes(placement)) {
        console.warn(
          "[ExtensionUiEvents] panel not offered there:",
          request.key,
          placement
        )
        return false
      }
      if (placement === "page") {
        if (!current.route) return false
        useExtensionsStore.getState().openPage(entry.view.key)
        current.route.setRoute("extension")
        return true
      }
      const key = entry.view.key
      if (!current.aux || !isExtensionAuxTab(key)) return false
      if (request.folderId != null) {
        const shown = useAppWorkspaceStore.getState().activeFolderId
        if (shown == null || String(shown) !== request.folderId) return false
      }
      current.route?.openConversations()
      current.aux.openTab(key)
      return true
    }

    const openConversation = async (id: number) => {
      const target = await personalAgentConversationTarget(id)
      // Loaded on use, as `useOpenTaskConversation` does: the tab store pulls
      // in the whole workspace store.
      const { useTabStore } = await import("@/stores/tab-store")
      latestRef.current.route?.openConversations()
      useTabStore
        .getState()
        .openTab(
          target.folder_id,
          target.conversation_id,
          target.agent_type,
          false,
          target.title ?? undefined
        )
    }

    const openTarget = (instance: InstanceId, target: NotifyTarget) => {
      const current = latestRef.current
      switch (target.kind) {
        case "panel":
          openPanel({ key: formatPanelKey(instance, target.panel) })
          return
        case "url":
          if (!WEB_URL.test(target.url)) return
          openInSystemBrowser(target.url).catch((error: unknown) => {
            toast.error(current.t("notify.openFailed"), {
              description: toErrorMessage(error),
            })
          })
          return
        case "task": {
          if (!current.route) return
          // The board, with the task's detail open. The page reads a focus
          // as it mounts; parked for a board already on screen, it would
          // only act on the next visit, so there it stays the board.
          const id = Number(target.taskId)
          if (current.route.routeId !== "tasks" && Number.isSafeInteger(id)) {
            requestTasksFocus({ folderId: null, taskId: id })
          }
          current.route.setRoute("tasks")
          return
        }
        case "conversation": {
          const id = Number(target.conversationId)
          if (!Number.isSafeInteger(id)) return
          openConversation(id).catch((error: unknown) => {
            toast.error(current.t("notify.openFailed"), {
              description: toErrorMessage(error),
            })
          })
          return
        }
      }
    }

    const showToast = (notification: ExtensionNotification) => {
      const { t: translate, nameOf: nameOfLatest } = latestRef.current
      const extension = useExtensionsStore
        .getState()
        .extensions.get(notification.instance)
      const from = extension ? nameOfLatest(extension) : notification.instance
      const open = notification.open
      // Extension text, as text: the title is the extension's own or its
      // name, so the toast always says who it is from.
      const heading = notification.title?.trim() || from
      const options = {
        description: notification.message,
        action: open
          ? {
              label: translate("notify.open"),
              onClick: () => openTarget(notification.instance, open),
            }
          : undefined,
      }
      switch (notification.tone) {
        case "success":
          toast.success(heading, options)
          return
        case "warning":
          toast.warning(heading, options)
          return
        case "error":
          toast.error(heading, options)
          return
        default:
          toast.info(heading, options)
      }
    }

    const notify = (notification: ExtensionNotification) => {
      if (notification.kind !== "system" || !isDesktop()) {
        showToast(notification)
        return
      }
      // Codeg's own notification settings on this device (plan deltas D83):
      // switched off, no system banner (the toast in the window instead);
      // "hide notification contents", the extension's name and nothing it
      // wrote, as the OS keeps it outside the app.
      const prefs = getDesktopNotificationPrefs()
      if (!prefs.enabled) {
        showToast(notification)
        return
      }
      const extension = useExtensionsStore
        .getState()
        .extensions.get(notification.instance)
      const from = extension
        ? latestRef.current.nameOf(extension)
        : notification.instance
      const title = prefs.hideBody ? from : notification.title?.trim() || from
      const body = prefs.hideBody ? "" : notification.message
      deliverSystemNotification(title, body).catch((error: unknown) => {
        console.error("[ExtensionUiEvents] system notification failed:", error)
        showToast(notification)
      })
    }

    keep(
      onOpenPanel((request) => {
        openPanel(request)
      }),
      "open-panel"
    )
    keep(onExtensionNotification(notify), "notify")
    return () => {
      disposed = true
      for (const unsubscribe of unsubscribers.splice(0)) unsubscribe()
    }
  }, [enabled])

  return null
}
