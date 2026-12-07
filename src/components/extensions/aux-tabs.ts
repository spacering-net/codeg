"use client"

/**
 * The extension tabs of the workspace side panel (plan §8.2 "工作区侧面板",
 * deltas D47, D53): panels placed in `workspace`, keyed
 * `ext:<instance>:<panel>`, under the same visibility rule as the built-in
 * non-file tabs. U3 replaces this file and wires `aux-panel-tab-order.ts`,
 * `aux-panel.tsx` (a branch rendering `<ExtensionPanelHost
 * placement="workspace">`) and the tab rail. Export names and shapes are
 * final.
 */

import type {
  ExtensionContributions,
  InstanceId,
  PanelKey,
} from "@/lib/extensions/types.gen"
import { useExtensionsEnabled } from "@/lib/extensions/experimental"
import { notImplemented } from "@/lib/extensions/not-implemented"

export interface ExtensionAuxTab {
  key: PanelKey
  instance: InstanceId
  /** The panel title in the current language. */
  label: string
  /** For `<ExtensionIcon>`. */
  extension: ExtensionContributions
  icon: string | null
}

const NO_TABS: readonly ExtensionAuxTab[] = []

/** The tabs, in order. Empty while the switch is off. */
export function useExtensionAuxTabs(): readonly ExtensionAuxTab[] {
  const enabled = useExtensionsEnabled()
  if (!enabled) return NO_TABS
  // NOT_IMPLEMENTED(U3)
  throw notImplemented("U3")
}
