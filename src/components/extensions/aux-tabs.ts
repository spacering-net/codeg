"use client"

/**
 * The extension tabs of the workspace side panel (plan §8.2 "工作区侧面板",
 * deltas D47, D53): panels placed in `workspace`, keyed
 * `ext:<instance>:<panel>`, under the same visibility rule as the built-in
 * non-file tabs (shown with a folder workspace, hidden in chat mode and
 * without a folder). `aux-panel.tsx` renders each with
 * `<ExtensionPanelHost placement="workspace">`; `aux-panel-tab-order.ts`
 * keeps their place in the stored order while they are away. Export names
 * and shapes are final.
 */

import { useMemo } from "react"

import type {
  ExtensionContributions,
  InstanceId,
  PanelKey,
} from "@/lib/extensions/types.gen"
import { useExtensionText } from "@/lib/extensions/text"
import { selectPanelsFor } from "@/stores/extensions-store"

import { useEnabledExtensions } from "./use-extension-ui"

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

/** The tabs, in the selectors' order (by instance id, then as declared).
 *  Empty while the switch is off. */
export function useExtensionAuxTabs(): readonly ExtensionAuxTab[] {
  // One store read, gated on the switch: while it is off this follows only
  // the switch, not the contributions.
  const extensions = useEnabledExtensions()
  const text = useExtensionText()
  return useMemo(() => {
    if (!extensions) return NO_TABS
    const entries = selectPanelsFor(extensions, "workspace")
    if (entries.length === 0) return NO_TABS
    return entries.map(({ extension, view }) => ({
      key: view.key,
      instance: extension.instance,
      label: text(view.panel.title).trim() || view.panel.id,
      extension,
      icon: view.panel.icon ?? null,
    }))
  }, [extensions, text])
}
