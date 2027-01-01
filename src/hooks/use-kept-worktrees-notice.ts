"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

/**
 * Says which worktrees stayed after conversations were deleted: an agent's own
 * goes with its conversation, unless something in it was changed. Takes what
 * `deleteConversation` came back with, for one conversation or several.
 */
export function useKeptWorktreesNotice(): (
  kept: readonly (string | null)[]
) => void {
  const t = useTranslations("Folder.conversation")
  return useCallback(
    (kept) => {
      const paths = kept.filter((path): path is string => Boolean(path))
      if (paths.length === 0) return
      toast.info(t("worktreeKept", { count: paths.length }), {
        description: paths.join("\n"),
        descriptionClassName: "whitespace-pre-line break-all",
        duration: 15_000,
      })
    },
    [t]
  )
}
