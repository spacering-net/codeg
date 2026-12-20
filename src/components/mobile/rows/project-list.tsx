"use client"

import { useMemo, type ReactNode } from "react"

import { excludeChatFolders } from "@/lib/folder-display"
import {
  folderTitleTintVars,
  normalizeFolderThemeColor,
} from "@/lib/theme-presets"
import type { FolderDetail, FolderGroupDetail } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/** A project's (or a scope's) icon: a small tile, tinted with the folder's
 *  colour — or plain, for one with none. */
export function ProjectIcon({
  color,
  children,
  className,
}: {
  color: string | null | undefined
  children: ReactNode
  className?: string
}) {
  const tint = folderTitleTintVars(normalizeFolderThemeColor(color))
  return (
    <span
      style={tint}
      className={cn(
        "flex size-[1.875rem] shrink-0 items-center justify-center rounded-[calc(var(--radius)*0.9)] bg-muted",
        tint ? "folder-title-tint" : "text-muted-foreground",
        className
      )}
    >
      {children}
    </span>
  )
}

export interface ProjectGroup {
  /** `null`: the projects in no group. */
  group: FolderGroupDetail | null
  members: FolderDetail[]
}

/**
 * The projects a phone lists — the open, top-level folders (a worktree
 * counts as its repository's) — in the groups the sidebar has them in, the
 * ungrouped last; and how many worktrees each has open.
 */
export function useProjectGroups(): {
  groups: ProjectGroup[]
  worktreesOf: (folderId: number) => number
} {
  const folders = useAppWorkspaceStore((s) => s.folders)
  const folderGroups = useAppWorkspaceStore((s) => s.folderGroups)
  return useMemo(() => {
    const roots = excludeChatFolders(folders).filter((f) => f.parent_id == null)
    const grouped: ProjectGroup[] = folderGroups
      .map((group) => ({
        group,
        members: roots.filter((f) => f.group_id === group.id),
      }))
      .filter((g) => g.members.length > 0)
    const loose = roots.filter(
      (f) =>
        f.group_id == null || !folderGroups.some((g) => g.id === f.group_id)
    )
    if (loose.length > 0) grouped.push({ group: null, members: loose })
    const worktrees = new Map<number, number>()
    for (const f of folders) {
      if (f.parent_id != null)
        worktrees.set(f.parent_id, (worktrees.get(f.parent_id) ?? 0) + 1)
    }
    return {
      groups: grouped,
      worktreesOf: (folderId: number) => worktrees.get(folderId) ?? 0,
    }
  }, [folders, folderGroups])
}
