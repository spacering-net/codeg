"use client"

import { MessagesSquare, SquarePen } from "lucide-react"
import { useTranslations } from "next-intl"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { cn } from "@/lib/utils"
import type { WorkTask } from "@/lib/types"

/**
 * Whether a requeue has a session to continue: a task canceled before its
 * first run ever bound a conversation has only the start-over path, so the
 * choice is not offered at all.
 */
export function canContinueSession(task: WorkTask): boolean {
  return task.conversation_id != null
}

/**
 * What a requeue does with the canceled run's session at the next start.
 * Continuing is the default: the common reason to stop a run is having
 * something to add that it had not been told yet, and the note then lands on
 * a session that still carries all of its context. Starting over is the
 * deliberate choice for a run that went the wrong way.
 */
export function TaskRequeueSessionSelect({
  value,
  onChange,
  disabled,
  className,
}: {
  /** `true` = continue the canceled session, `false` = a new session. */
  value: boolean
  onChange: (continueSession: boolean) => void
  disabled?: boolean
  className?: string
}) {
  const t = useTranslations("Tasks")
  return (
    <Select
      value={value ? "continue" : "fresh"}
      onValueChange={(v) => onChange(v === "continue")}
      disabled={disabled}
    >
      {/* The glyph rides inside SelectItem, so the trigger mirrors icon and
          label together — the same shape as the follow-up scenario picker. */}
      <SelectTrigger
        size="sm"
        className={cn("w-auto min-w-0 max-w-[16rem] text-xs", className)}
        aria-label={t("requeueSessionLabel")}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value="continue">
          <MessagesSquare
            className="size-3.5 text-muted-foreground"
            aria-hidden="true"
          />
          {t("requeueSessionContinue")}
        </SelectItem>
        <SelectItem value="fresh">
          <SquarePen
            className="size-3.5 text-muted-foreground"
            aria-hidden="true"
          />
          {t("requeueSessionFresh")}
        </SelectItem>
      </SelectContent>
    </Select>
  )
}
