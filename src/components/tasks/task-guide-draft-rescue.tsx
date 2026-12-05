"use client"

import { useEffect, useRef } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { copyTextToClipboard } from "@/lib/utils"
import { useTasksView } from "@/contexts/tasks-view-context"
import { guideDrafts } from "./task-guide-drafts"

/**
 * Hands back guidance left unsent for a task that left the board (deleted
 * from another window, say): no box can open for it any more, so a toast
 * offers the words for copying. Mounted once, with the always-mounted task
 * list (`TasksViewProvider`), so it sees every deletion whichever page is
 * open. It compares against the rows the list held a moment ago — a task
 * never seen (not loaded yet) is left alone.
 */
export function GuideDraftRescue() {
  const t = useTranslations("Tasks")
  const { tasks } = useTasksView()
  const seen = useRef<Set<number>>(new Set())
  useEffect(() => {
    const now = new Set(tasks.map((task) => task.id))
    for (const id of seen.current) {
      if (now.has(id)) continue
      const draft = guideDrafts.get(id)
      if (!draft?.text.trim()) continue
      guideDrafts.delete(id)
      const text = draft.text
      toast(t("guideStateGone"), {
        duration: Infinity,
        action: {
          label: t("guideCopy"),
          onClick: () => {
            void copyTextToClipboard(text)
          },
        },
      })
    }
    seen.current = now
  }, [tasks, t])
  return null
}
