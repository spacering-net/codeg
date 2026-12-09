"use client"

/**
 * One way to act on the window for every extension surface: show a
 * conversation, task or folder (the declarative actions
 * `codeg.openConversation` / `codeg.openFolder` / `codeg.openTask`, an iframe
 * panel's `ui/open`, a notification's target), and open an extension's panel
 * (`ui/openPanel`'s event, `ui/launchPanel`, `codeg.launchPanel`).
 *
 * The callers check their own params first and say what failed their own
 * way; these only act. The tab store is loaded on use, as
 * `useOpenTaskConversation` does: it pulls in the whole workspace store.
 */

import {
  dropFrameLaunch,
  postFrameLaunch,
} from "@/components/extensions/frame/launch"
import type { WorkbenchRouteId } from "@/contexts/workbench-route-context"
import { personalAgentConversationTarget, workTaskGet } from "@/lib/api"
import { isExtensionAuxTab, type AuxTabKey } from "@/lib/aux-panel-tab-order"
import { formatPanelKey } from "@/lib/extensions/ids"
import type {
  InstanceId,
  OpenPanelRequest,
  PanelPlacement,
} from "@/lib/extensions/types.gen"
import { requestTasksFocus } from "@/lib/workbench-focus"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { selectPanel, useExtensionsStore } from "@/stores/extensions-store"

/** The window's workbench route, as far as these need it. */
export interface WorkbenchNavigator {
  setRoute: (id: WorkbenchRouteId) => void
  openConversations: () => void
}

/** The window's side panel, as far as these need it. */
export interface AuxTabOpener {
  openTab: (tab: AuxTabKey) => void
}

/** Conversation `id` in its folder's tab, on the conversations view. */
export async function openConversationById(
  route: WorkbenchNavigator | null,
  id: number
): Promise<void> {
  const target = await personalAgentConversationTarget(id)
  const { useTabStore } = await import("@/stores/tab-store")
  route?.openConversations()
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

/** Folder `id` in the workspace, with a draft conversation in it — as a new
 *  worktree opens (`branch-dropdown.tsx`). */
export async function openFolderById(
  route: WorkbenchNavigator,
  id: number
): Promise<void> {
  const folder = await useAppWorkspaceStore
    .getState()
    .addFolderToWorkspaceById(id)
  const { useTabStore } = await import("@/stores/tab-store")
  route.openConversations()
  useTabStore.getState().openNewConversationTab(folder.id, folder.path)
}

/** The board with task `taskId`'s detail open (a board already on screen
 *  hears the request too), on `folderId`'s project when known. */
export function showTaskOnBoard(
  route: WorkbenchNavigator,
  folderId: number | null,
  taskId: number
): void {
  requestTasksFocus({ folderId, taskId })
  route.setRoute("tasks")
}

/** Task `id` on the board of its project. */
export async function openTaskById(
  route: WorkbenchNavigator,
  id: number
): Promise<void> {
  const task = await workTaskGet(id)
  showTaskOnBoard(route, task.folder_id, task.id)
}

/** What is open in the window around the panel being opened. */
export interface PanelOpeners {
  route: WorkbenchNavigator | null
  aux: AuxTabOpener | null
}

/**
 * Opens `request`'s panel as an aux tab (`workspace`) or as the `extension`
 * page, in the placement it asks for or else its first one; whether it was.
 * A panel that is not contributed now, or not in that placement, is not; nor
 * is a request naming a folder this window does not show.
 */
export function openExtensionPanel(
  request: OpenPanelRequest,
  { route, aux }: PanelOpeners
): boolean {
  const entry = selectPanel(
    useExtensionsStore.getState().extensions,
    request.key
  )
  if (!entry) {
    console.warn("[Extensions] no such panel now:", request.key)
    return false
  }
  const { placements } = entry.view.panel
  const placement = request.placement ?? placements[0]
  if (!placement || !placements.includes(placement)) {
    console.warn(
      "[Extensions] panel not offered there:",
      request.key,
      placement
    )
    return false
  }
  if (placement === "page") {
    if (!route) return false
    useExtensionsStore.getState().openPage(entry.view.key)
    route.setRoute("extension")
    return true
  }
  const key = entry.view.key
  if (!aux || !isExtensionAuxTab(key)) return false
  if (request.folderId != null) {
    const shown = useAppWorkspaceStore.getState().activeFolderId
    if (shown == null || String(shown) !== request.folderId) return false
  }
  route?.openConversations()
  aux.openTab(key)
  return true
}

/** Why {@link launchExtensionPanel} did not open the panel. */
export type LaunchRefusal = "noPanel" | "tooLarge" | "notOpened"

/** The largest `launch`, as compact JSON, in bytes
 *  (`codeg_extension::frame::MAX_FRAME_LAUNCH_BYTES`). */
export const MAX_FRAME_LAUNCH_BYTES = 4096

/**
 * `value` as JSON within {@link MAX_FRAME_LAUNCH_BYTES}, read back from that
 * JSON: what is measured is what is delivered (a port would carry an
 * `ArrayBuffer` or a `Date` as it is; JSON makes them `{}` or a string).
 * `null` when it is not JSON or too large.
 */
function launchData(value: unknown): { data: unknown } | null {
  let text: string | undefined
  try {
    text = JSON.stringify(value)
  } catch {
    return null
  }
  if (
    text === undefined ||
    new TextEncoder().encode(text).length > MAX_FRAME_LAUNCH_BYTES
  ) {
    return null
  }
  return { data: JSON.parse(text) as unknown }
}

/**
 * `ui/launchPanel` and `codeg.launchPanel`: opens `instance`'s own panel
 * `panel` in this window (as {@link openExtensionPanel}), and leaves
 * `launch` (when given, as JSON) for it there: an iframe panel in that
 * placement gets it as `FrameContext.launch` under a new id. `null` when it
 * opened, else why not.
 */
export function launchExtensionPanel(
  instance: InstanceId,
  params: { panel: string; placement?: PanelPlacement; launch?: unknown },
  openers: PanelOpeners
): LaunchRefusal | null {
  const key = formatPanelKey(instance, params.panel)
  const entry = selectPanel(useExtensionsStore.getState().extensions, key)
  // Only the extension's own panels: the key is made from its instance.
  if (!entry || entry.extension.instance !== instance) return "noPanel"
  let data: { data: unknown } | null = null
  if (params.launch !== undefined && params.launch !== null) {
    data = launchData(params.launch)
    if (!data) return "tooLarge"
  }
  // The placement it opens in (as `openExtensionPanel` picks it): the
  // launch is for the panel shown there.
  const placement = params.placement ?? entry.view.panel.placements[0]
  // Left before the open, so a frame that mounts and connects right away
  // finds it; only an iframe panel takes one.
  const launch =
    data && placement && entry.view.panel.ui === "frame"
      ? postFrameLaunch(entry.view.key, placement, data.data)
      : null
  const opened = openExtensionPanel(
    { key: entry.view.key, placement: params.placement },
    openers
  )
  if (!opened) {
    if (launch && placement) dropFrameLaunch(entry.view.key, placement, launch)
    return "notOpened"
  }
  return null
}
