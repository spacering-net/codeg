"use client"

/**
 * Extension viewers of files (plan §8.5 `fileViewers`, phase two): a file
 * matching a viewer's globs can open in the extension's frame panel. A
 * `writable` viewer edits through Codeg's editor buffer and save flow
 * (`fileViewer/read`, `fileViewer/write` frame calls, checked against the
 * buffer revision), never the disk directly.
 *
 * Owner after K2: B5 (with its wiring in `file-workspace-panel.tsx`,
 * `file-workspace-header.tsx`, and the frame host's routing of the two
 * calls once FR2's frame changes are merged).
 */

import type {
  FileViewerContribution,
  InstanceId,
} from "@/lib/extensions/types.gen"
import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionFileViewerChoice {
  instance: InstanceId
  viewer: FileViewerContribution
}

/** The viewers whose patterns match `path` (relative to the folder). */
export function useExtensionFileViewers(
  path: string | null
): ExtensionFileViewerChoice[] {
  const enabled = useExtensionUiEnabled()
  void path
  if (!enabled) return []
  // NOT_IMPLEMENTED(B5)
  return []
}

export interface ExtensionFileViewerProps {
  /** The file tab's id (its editor buffer). */
  tabId: string
  /** The chosen viewer. */
  choice: ExtensionFileViewerChoice
}

/** A file shown in an extension's frame panel. */
export function ExtensionFileViewer(props: ExtensionFileViewerProps) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B5)
  return <span hidden data-ext-stub="B5" />
}
