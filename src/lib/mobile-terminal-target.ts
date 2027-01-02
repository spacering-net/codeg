import { getHomeDirectory } from "@/lib/api"
import { excludeChatFolders } from "@/lib/folder-display"
import { loadLastActiveContext } from "@/lib/last-active-context-storage"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import type { DbConversationSummary, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

export interface MobileTerminalTarget {
  folderId: number
  workingDir: string
}

export interface WorkspaceTerminalTargetSlice {
  activeFolderId: number | null
  folders: readonly FolderDetail[]
  allFolders: readonly FolderDetail[]
  conversations: readonly Pick<
    DbConversationSummary,
    "folder_id" | "updated_at"
  >[]
}

let cachedHome: { scope: string; path: string } | null = null

function homeScope(): string {
  return String(getActiveRemoteConnectionId() ?? "local")
}

function normalizeDir(raw: string): string {
  const trimmed = raw.trim()
  if (!trimmed) return ""
  const stripped = trimmed.replace(/[\\/]+$/, "")
  return stripped || (trimmed.startsWith("/") ? "/" : trimmed)
}

export function isRegularProjectFolder(
  folder: FolderDetail | null | undefined
): folder is FolderDetail {
  return Boolean(
    folder &&
    folder.kind !== "chat" &&
    folder.kind !== "personal" &&
    typeof folder.path === "string" &&
    folder.path.trim().length > 0
  )
}

/**
 * Synchronous resolution of Tiers 1 & 2:
 *   1. Current active regular project directory
 *   2. Most recent regular project directory (remembered draft folder ->
 *      latest conversation's regular folder -> open regular folders)
 */
export function resolveKnownProjectTerminalTargetFromState(
  state: WorkspaceTerminalTargetSlice
): MobileTerminalTarget | null {
  const active =
    state.activeFolderId != null
      ? state.allFolders.find((f) => f.id === state.activeFolderId)
      : null
  if (isRegularProjectFolder(active)) {
    return { folderId: active.id, workingDir: active.path }
  }

  const openRegular = excludeChatFolders(state.folders).filter(
    isRegularProjectFolder
  )
  const allRegular = excludeChatFolders(state.allFolders).filter(
    isRegularProjectFolder
  )
  const candidates = openRegular.length > 0 ? openRegular : allRegular
  if (candidates.length === 0) return null

  const byId = new Map<number, FolderDetail>()
  for (const folder of candidates) byId.set(folder.id, folder)

  const lastCtx = loadLastActiveContext()
  if (lastCtx && !lastCtx.isChat && lastCtx.folderId > 0) {
    const remembered =
      byId.get(lastCtx.folderId) ??
      allRegular.find((f) => f.id === lastCtx.folderId)
    if (isRegularProjectFolder(remembered)) {
      return { folderId: remembered.id, workingDir: remembered.path }
    }
  }

  let latestFolder: FolderDetail | null = null
  let latestRank = -Infinity
  for (const conv of state.conversations) {
    if (conv.folder_id == null) continue
    const folder = byId.get(conv.folder_id)
    if (!folder) continue
    const parsed = Date.parse(conv.updated_at)
    const rank = Number.isFinite(parsed) ? parsed : 0
    if (latestFolder === null || rank > latestRank) {
      latestRank = rank
      latestFolder = folder
    }
  }
  if (latestFolder) {
    return { folderId: latestFolder.id, workingDir: latestFolder.path }
  }

  return { folderId: candidates[0].id, workingDir: candidates[0].path }
}

export function resolveKnownProjectTerminalTarget(): MobileTerminalTarget | null {
  return resolveKnownProjectTerminalTargetFromState(
    useAppWorkspaceStore.getState()
  )
}

/**
 * Full 3-tier fallback for mobile terminal launch:
 *   1. Current active regular project directory
 *   2. Most recent regular project directory
 *   3. Host `$HOME` via `/api/get_home_directory`
 */
export async function resolveMobileTerminalTarget(): Promise<MobileTerminalTarget | null> {
  const project = resolveKnownProjectTerminalTarget()
  if (project) return project

  const scope = homeScope()
  if (cachedHome && cachedHome.scope === scope && cachedHome.path) {
    return { folderId: 0, workingDir: cachedHome.path }
  }

  try {
    const home = normalizeDir(await getHomeDirectory())
    if (!home) return null
    cachedHome = { scope, path: home }
    return { folderId: 0, workingDir: home }
  } catch (err) {
    console.error("[mobile-terminal] failed to resolve home directory:", err)
    return null
  }
}

export function __resetMobileTerminalHomeCacheForTests(): void {
  cachedHome = null
}
