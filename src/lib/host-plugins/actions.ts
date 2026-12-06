import { pluginClientSurfaceKey, pluginPanelKey } from "./selectors"
import type { PluginUiAction } from "./types"

export interface PluginUiActionHandlers {
  pluginId: string
  openWorkspacePanel?: (panelKey: string) => void
  openScreen?: (screenKey: string) => void
  callMethod?: (
    pluginId: string,
    method: string,
    input: unknown
  ) => unknown | Promise<unknown>
  insertText?: (text: string) => void
  openClientSurface?: (surfaceKey: string) => void
}

/**
 * Unified UI action dispatcher shared by command rows, menus, panels, and
 * future screen / surface triggers.
 */
export async function executePluginUiAction(
  action: PluginUiAction,
  handlers: PluginUiActionHandlers
): Promise<boolean> {
  switch (action.type) {
    case "openWorkspacePanel":
      if (!handlers.openWorkspacePanel) return false
      handlers.openWorkspacePanel(
        pluginPanelKey(handlers.pluginId, action.panelId)
      )
      return true
    case "openScreen":
      if (!handlers.openScreen) return false
      handlers.openScreen(`${handlers.pluginId}:${action.screenId}`)
      return true
    case "callMethod":
      if (!handlers.callMethod) return false
      await handlers.callMethod(
        handlers.pluginId,
        action.method,
        action.input ?? null
      )
      return true
    case "insertText":
      if (!handlers.insertText) return false
      handlers.insertText(action.text)
      return true
    case "openClientSurface":
      if (!handlers.openClientSurface) return false
      handlers.openClientSurface(
        pluginClientSurfaceKey(handlers.pluginId, action.surfaceId)
      )
      return true
  }
}
