"use client"

import { useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import type { WorkTask } from "@/lib/types"
import { TaskGuideBox } from "./task-guide-box"

interface TaskGuideDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  task: WorkTask | null
  /** The task left the board while the dialog was open (see `TaskGuideBox`). */
  gone?: boolean
}

/**
 * "引导" from a card: the guide box, for a card that has nowhere to unfold
 * one. A fresh box per open — the dialog's content unmounts when it closes —
 * and a send closes it, the toast saying how the guidance went out. `task` is
 * the LIVE row: should the task move on while the user writes, the box stays
 * open with the text and offers the send the task takes now.
 */
export function TaskGuideDialog({
  open,
  onOpenChange,
  task,
  gone,
}: TaskGuideDialogProps) {
  const t = useTranslations("Tasks")
  if (!task) return null
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[32rem]">
        <DialogHeader>
          <DialogTitle>{t("actionGuide")}</DialogTitle>
          <DialogDescription>{t("guideDialogDescription")}</DialogDescription>
        </DialogHeader>
        <TaskGuideBox
          task={task}
          gone={gone}
          open={open}
          autoFocus
          onSent={() => onOpenChange(false)}
          footerStart={
            <Button
              type="button"
              variant="ghost"
              size="sm"
              onClick={() => onOpenChange(false)}
            >
              {t("cancel")}
            </Button>
          }
        />
      </DialogContent>
    </Dialog>
  )
}
