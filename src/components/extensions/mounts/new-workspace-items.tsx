"use client"

/**
 * Extension fields in the new-workspace and new-worktree forms (plan §8.5
 * `newWorkspaceItems`, phase two): selects, toggles and searches whose
 * choices become a patch to the form's draft (`newWorkspaceApply`), checked
 * by Codeg before it is applied.
 *
 * Owner after K2: B6 (with its wiring in `workspace-folder-dialog.tsx` and
 * `branch-dropdown.tsx`).
 */

import type {
  NewWorkspaceDraft,
  NewWorkspacePatch,
  NewWorkspaceTarget,
} from "@/lib/extensions/types.gen"
import { useExtensionUiEnabled } from "@/components/extensions/use-extension-ui"

export interface ExtensionNewWorkspaceItemsProps {
  /** Which form. */
  target: NewWorkspaceTarget
  /** The form's draft now. */
  draft: NewWorkspaceDraft
  /** Applies a checked patch to the form. */
  onApplyPatch: (patch: NewWorkspacePatch) => void
}

/** The extensions' fields of a new-workspace form. */
export function ExtensionNewWorkspaceItems(
  props: ExtensionNewWorkspaceItemsProps
) {
  const enabled = useExtensionUiEnabled()
  void props
  if (!enabled) return null
  // NOT_IMPLEMENTED(B6)
  return null
}

/** Checks a patch an extension proposed: absolute path, valid branch name,
 *  no other fields. `null` when nothing in it may be applied. */
export function checkNewWorkspacePatch(
  patch: NewWorkspacePatch,
  target: NewWorkspaceTarget
): NewWorkspacePatch | null {
  void patch
  void target
  // NOT_IMPLEMENTED(B6)
  return null
}
