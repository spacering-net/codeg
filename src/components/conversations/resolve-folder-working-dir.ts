import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/**
 * Resolve a folder's filesystem path from loaded workspace folders before
 * falling back to a non-empty caller path; returns `null` rather than `""`.
 */
export function resolveFolderWorkingDir(
  folderId: number,
  fallback?: string | null
): string | null {
  const path = useAppWorkspaceStore
    .getState()
    .allFolders.find((folder) => folder.id === folderId)?.path
  if (path) return path
  return fallback || null
}
