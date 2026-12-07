"use client"

/**
 * The sidebar navigation rows of extension pages (plan §8.2 "侧栏导航入口"):
 * one row per extension whose panel declares `nav`, after the built-in rows,
 * by extension id; the same rows in the status bar's quick actions menu, and
 * a visibility switch each under "Extensions" in the sidebar display options
 * (key `ext:<instance>:<panel>`, kept while the extension is away). U3
 * replaces this file and wires `sidebar.tsx`, `quick-actions-menu.tsx` and
 * `sidebar-view-mode-storage.ts`. Export names and shapes are final.
 */

import type {
  ExtensionContributions,
  InstanceId,
  NavBadgeTone,
  PanelKey,
} from "@/lib/extensions/types.gen"
import { useExtensionsEnabled } from "@/lib/extensions/experimental"
import { notImplemented } from "@/lib/extensions/not-implemented"

/** One row, ready to render. */
export interface ExtensionNavRow {
  /** The panel key; also the visibility preference key. */
  key: PanelKey
  instance: InstanceId
  /** The panel title in the current language. */
  title: string
  /** The extension name in the current language; `null` when it equals the
   *  title (then it is not shown). */
  hint: string | null
  /** For `<ExtensionIcon>`. */
  extension: ExtensionContributions
  icon: string | null
  /** Count above 0, or `null` (no badge). */
  badge: { count: number; tone: NavBadgeTone } | null
}

const NO_ROWS: readonly ExtensionNavRow[] = []

/** The rows, in order. Empty while the switch is off. */
export function useExtensionNavRows(): readonly ExtensionNavRow[] {
  const enabled = useExtensionsEnabled()
  if (!enabled) return NO_ROWS
  // NOT_IMPLEMENTED(U3)
  throw notImplemented("U3")
}

/**
 * Opens an extension page: remembers it in the store (`openPage`), switches
 * to the `extension` route, and closes the mobile sidebar drawer first.
 */
export function useOpenExtensionPage(): (key: PanelKey) => void {
  return () => {
    // NOT_IMPLEMENTED(U3)
    throw notImplemented("U3")
  }
}

export interface ExtensionNavBadgeProps {
  count: number
  tone: NavBadgeTone
  className?: string
}

/** The row-end count: primary tint for `attention`, red for `error`, with
 *  the full sentence for screen readers. Nothing for 0. */
export function ExtensionNavBadge({ count }: ExtensionNavBadgeProps) {
  if (count <= 0) return null
  // NOT_IMPLEMENTED(U3)
  return <span data-ext-stub="U3" hidden />
}
