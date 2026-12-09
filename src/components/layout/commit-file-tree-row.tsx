"use client"

import {
  CommitFileAdditions,
  CommitFileChanges,
  CommitFileDeletions,
  CommitFileIcon,
  CommitFilePath,
  CommitFileStatus,
  type CommitFileStatusProps,
} from "@/components/ai-elements/commit"
import { FileTreeIcon } from "@/components/ai-elements/file-tree"

interface CommitFileTreeRowContentProps {
  path: string
  name: string
  /** Git status: one letter for a commit's files, the two-column porcelain
   *  code (` M`, `MM`…) for the working tree. Omit for a tree whose rows all
   *  share one status, e.g. the untracked list. */
  status?: string
  statusKind?: CommitFileStatusProps["status"]
  additions?: number
  deletions?: number
}

/**
 * The inside of a changed-file row in a FileTree (working-tree changes, a
 * commit's files, a push's files):
 *
 *   [icon] name ………………… +3 -1 [M]
 *
 * The file icon takes the leading slot a sibling folder spends on its chevron,
 * so file and folder names start in one column at every depth. The status
 * letter sits in a fixed-width trailing column instead: as the leading glyph,
 * its one or two characters pushed each name a different distance and nothing
 * lined up.
 */
export function CommitFileTreeRowContent({
  path,
  name,
  status,
  statusKind,
  additions = 0,
  deletions = 0,
}: CommitFileTreeRowContentProps) {
  const statusLabel = status?.trim()
  return (
    <>
      <FileTreeIcon>
        <CommitFileIcon />
      </FileTreeIcon>
      <CommitFilePath className="min-w-0 flex-1" title={path}>
        {name}
      </CommitFilePath>
      <CommitFileChanges>
        <CommitFileAdditions count={additions} />
        <CommitFileDeletions count={deletions} />
      </CommitFileChanges>
      {statusLabel && statusKind ? (
        <CommitFileStatus
          status={statusKind}
          className="w-4 shrink-0 text-center"
        >
          {statusLabel}
        </CommitFileStatus>
      ) : null}
    </>
  )
}
