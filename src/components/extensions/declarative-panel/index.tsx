"use client"

/**
 * A json-render panel (`ui: "declarative"`, plan §8.3). U5 replaces this
 * file: renderer, property-path guard, work budget, panel actions
 * (`panel/request`) and host actions (`openConversation`, `openFolder`,
 * `openTask`, `draftMessage` via `requestComposerDraft`, `openUrl`, `copy`).
 * The export name and props are final.
 */

import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import { cn } from "@/lib/utils"

export type ExtensionPanelProps = ExtensionPanelRenderProps

export function ExtensionPanel({ view, className }: ExtensionPanelProps) {
  // NOT_IMPLEMENTED(U5): render `view.spec` with `view.state`.
  return (
    <div
      data-ext-stub="U5"
      data-panel-key={view.key}
      className={cn("h-full min-h-0", className)}
    />
  )
}
