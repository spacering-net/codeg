"use client"

/**
 * The one entry point for showing an extension panel (plan §11.4.1
 * "前端"): every mount point (aux tab, full page) renders this with a panel
 * key, and it picks the renderer by the panel's `ui`.
 *
 * - Switch off: renders nothing.
 * - The panel is not contributed right now (extension disabled, reloading,
 *   uninstalled): a short note, never a stale panel.
 * - A `ui` this build does not know: "needs a newer Codeg".
 */

import { useMemo } from "react"
import { useTranslations } from "next-intl"

import { ExtensionPanel } from "@/components/extensions/declarative-panel"
import { ExtensionFramePanel } from "@/components/extensions/frame"
import { useExtensionsEnabled } from "@/lib/extensions/experimental"
import { parsePanelKey } from "@/lib/extensions/ids"
import type {
  ExtensionContributions,
  InstanceId,
  PanelContext,
  PanelKey,
  PanelPlacement,
  PanelView,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import { livePanelView, useExtensionsStore } from "@/stores/extensions-store"

export interface ExtensionPanelHostProps {
  /** `ext:<instance>:<panel>`. */
  panelKey: PanelKey
  /** Where it is shown. */
  placement: PanelPlacement
  /** The window's workspace folder and conversation, if any. */
  context?: PanelContext | null
  /** Where a launch opens the panel (`ExtensionPanelRenderProps`). */
  launchTarget?: boolean
  className?: string
}

interface FoundPanel {
  extension: ExtensionContributions
  view: PanelView
}

/** The panel behind `key` in the store's contributions, or `null`. */
export function findPanel(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  key: PanelKey
): FoundPanel | null {
  const parts = parsePanelKey(key)
  if (!parts) return null
  const extension = extensions.get(parts.instance)
  if (!extension) return null
  const view = extension.panels.find((panel) => panel.key === key)
  return view ? { extension, view } : null
}

export function ExtensionPanelHost({
  panelKey,
  placement,
  context = null,
  launchTarget = false,
  className,
}: ExtensionPanelHostProps) {
  const enabled = useExtensionsEnabled()
  const extensions = useExtensionsStore((state) => state.extensions)
  // Only this panel's pushes re-render it, not every extension's.
  const live = useExtensionsStore((state) => state.panelStates.get(panelKey))
  const found = useMemo(() => {
    const entry = findPanel(extensions, panelKey)
    return entry && { ...entry, view: livePanelView(entry.view, live) }
  }, [extensions, panelKey, live])

  if (!enabled) return null
  if (!found) {
    return <PanelNote className={className} kind="unavailable" />
  }

  const { extension, view } = found
  switch (view.panel.ui) {
    case "declarative":
      return (
        <ExtensionPanel
          key={`${extension.activation}:${view.key}`}
          view={view}
          extension={extension}
          placement={placement}
          context={context}
          className={className}
        />
      )
    case "frame":
      return (
        <ExtensionFramePanel
          key={`${extension.activation}:${view.key}`}
          view={view}
          extension={extension}
          placement={placement}
          context={context}
          launchTarget={launchTarget}
          className={className}
        />
      )
    default:
      return <PanelNote className={className} kind="unsupported" />
  }
}

function PanelNote({
  kind,
  className,
}: {
  kind: "unavailable" | "unsupported"
  className?: string
}) {
  const t = useTranslations("extensions.F0")
  return (
    <div
      role="status"
      className={cn(
        "flex h-full min-h-0 items-center justify-center p-6 text-center text-xs text-muted-foreground",
        className
      )}
    >
      {kind === "unavailable"
        ? t("panel.unavailable")
        : t("panel.needsNewerCodeg")}
    </div>
  )
}
