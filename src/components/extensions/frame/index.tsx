"use client"

/**
 * An iframe panel (`ui: "frame"`, plan §8.4 P7a). FR replaces this file:
 * `extensions_frame_open` → `srcdoc` in a sandboxed iframe, the
 * MessagePort bridge (`extensions_frame_call`), context pushes, resizing,
 * `extensions_frame_close`; on a Windows desktop window of a remote
 * workspace it shows "open this workspace in a browser" instead. The export
 * name and props are final.
 */

import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import { cn } from "@/lib/utils"

export type ExtensionFramePanelProps = ExtensionPanelRenderProps

export function ExtensionFramePanel({
  view,
  className,
}: ExtensionFramePanelProps) {
  // NOT_IMPLEMENTED(FR): load and bridge the frame.
  return (
    <div
      data-ext-stub="FR"
      data-panel-key={view.key}
      className={cn("h-full min-h-0", className)}
    />
  )
}
