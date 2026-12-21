"use client"

import { useEffect, useRef } from "react"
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

/**
 * Runs `onShown` each time an aux-panel tab comes on screen (see
 * `useAuxTabActive`): when the tab body mounts already showing, and every time
 * it is picked again — or the workbench route hands the workspace back — while
 * it stays mounted behind the others. A tab that only refreshes on events of
 * its own uses this to catch up on what it may have missed meanwhile.
 *
 * `onShown` is read when it fires, so it may change on every render; it decides
 * for itself whether a refresh is due (say, not while a first load is running).
 */
export function useAuxTabShown(tab: string, onShown: () => void): void {
  const active = useAuxTabActive(tab)
  const onShownRef = useRef(onShown)
  useEffect(() => {
    onShownRef.current = onShown
  })
  useEffect(() => {
    if (active) onShownRef.current()
  }, [active])
}
