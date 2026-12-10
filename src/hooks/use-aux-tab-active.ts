"use client"

import { useOptionalAuxPanelTabs } from "@/contexts/aux-panel-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"

/**
 * Whether an aux-panel tab is on screen right now: the panel is open, the tab
 * is the selected one, and no full-page workbench route has collapsed the
 * panel out of view.
 *
 * Tab bodies stay mounted once opened (`forceMount`), and the panel stays
 * mounted — at zero width — while a workbench route covers the workspace, so
 * "mounted" says nothing about "seen". A tab whose work costs something per
 * change (a forge request on every folder switch, say) asks this before doing
 * it.
 *
 * A tab body rendered outside a panel has no panel to be hidden by, so it
 * counts as on screen.
 *
 * The tab is an `AuxTabKey`; an extension's tab asks with its panel key
 * (`ext:<instance>:<panel>`), which is a plain string where it comes from.
 */
export function useAuxTabActive(tab: string): boolean {
  // Not the full panel context: its width changes on every drag step.
  const panel = useOptionalAuxPanelTabs()
  const route = useOptionalWorkbenchRoute()
  if (!panel) return true
  return (
    panel.isOpen && panel.activeTab === tab && (route?.isConversations ?? true)
  )
}
