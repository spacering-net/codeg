/**
 * Files dragged from the system onto a desktop window. Tauri takes those
 * drags, so the page (and any iframe in it) gets no DOM drag events for them;
 * it gets these window-wide events instead, with a position to hit-test.
 */

import { detectPlatform } from "@/hooks/use-platform"
import { disposeTauriListener } from "@/lib/tauri-listener"
import { isDesktop } from "@/lib/transport"

/** One of Tauri's drag events for this window. */
export type OsDragEvent =
  | { type: "enter" | "drop"; paths: string[]; position: OsDragPosition }
  | { type: "over"; position: OsDragPosition }
  | { type: "leave" }

export interface OsDragPosition {
  x: number
  y: number
}

/**
 * Where an OS drag is, in the page's CSS pixels. Tauri calls every position
 * physical, but only the one it has on Windows is: on macOS it is in window
 * points and on Linux in GTK's logical pixels, which CSS pixels are already.
 */
export function osDragClientPoint(position: OsDragPosition): OsDragPosition {
  const scale =
    detectPlatform() === "windows" ? window.devicePixelRatio || 1 : 1
  return { x: position.x / scale, y: position.y / scale }
}

/**
 * The files among what an OS drag says it carries. On Linux it lists every
 * dragged URI, so a web address (or a `file://` one of another host) is there
 * too: only an absolute path is a file.
 */
export function osDragFilePaths(paths: readonly string[]): string[] {
  const windows = detectPlatform() === "windows"
  return paths.filter((path) =>
    windows ? /^(?:[a-z]:[\\/]|\\\\)/i.test(path) : path.startsWith("/")
  )
}

/**
 * Hears this window's OS drags until the returned function is called. Does
 * nothing in a browser. `scope` names the listener in warnings.
 */
export function listenOsDrag(
  handler: (event: OsDragEvent) => void,
  scope: string
): () => void {
  if (!isDesktop()) return () => {}
  let stopped = false
  let unlisten: (() => void | Promise<void>) | null = null
  void (async () => {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview")
    if (stopped) return
    const off = await getCurrentWebview().onDragDropEvent((event) => {
      if (!stopped) handler(event.payload)
    })
    if (stopped) disposeTauriListener(off, scope)
    else unlisten = off
  })().catch((error) => {
    console.warn(`[${scope}] cannot hear OS drags:`, error)
  })
  return () => {
    stopped = true
    disposeTauriListener(unlisten, scope)
  }
}
