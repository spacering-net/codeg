"use client"

/** [Ignore] on a row waiting on the owner: the row as it stands let go of —
 *  out of the list at once (7.4), out of every list and count once the
 *  server keeps it, and back only when it moves on (stuck again, a new
 *  question). A card's row lets go of the card itself, as its own [Ignore]
 *  in the conversation does: its assistant's face and the roster no longer
 *  wait on it either. Back at once if it could not be kept. */

import { useState } from "react"
import { useTranslations } from "next-intl"
import { EyeOff } from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import {
  personalAgentActivityDismiss,
  personalAgentNoticeIgnore,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { ActivityRow } from "@/lib/types"
import {
  leaveRow,
  returnRow,
  rowsCool,
} from "@/stores/personal-agent-activity-leaving-store"
import { refreshActivity } from "@/stores/personal-agent-activity-store"

import type { RowScope } from "./work-cards"

export function DismissButton({
  row,
  scope,
  group,
}: {
  row: ActivityRow
  scope: RowScope
  group: string
}) {
  const t = useTranslations("PersonalAgent.feed")
  const [busy, setBusy] = useState(false)
  const mark = row.dismiss
  if (scope.readOnly || scope.mode !== "v2" || !mark) return null
  return (
    <Button
      size="icon-xs"
      variant="ghost"
      className="text-muted-foreground hover:text-foreground"
      disabled={busy}
      title={t("ignoreHint")}
      aria-label={t("ignore")}
      data-pa-row-dismiss={row.key}
      onClick={(e) => {
        // The second click of one meant for a row that just left.
        if (rowsCool(e.detail)) return
        setBusy(true)
        const left = leaveRow(row.key, group, scope.list)
        // A card's row lets go of the card itself (its face and the roster
        // with it); one whose pull request can no longer be read waits on
        // that too — the row's own, its mark saying why — so that goes as
        // well (a card ignored already only shows again for it). On a codeg
        // that cannot let go of a card: the row's mark alone.
        // Both kept in one write; refused when the card moved on since the
        // row read it.
        const notice = scope.can("card_ignore") ? row.notice : undefined
        const ignored = notice
          ? personalAgentNoticeIgnore(notice.id, {
              phase: notice.phase ?? null,
              updatedAt: notice.updated_at ?? null,
              rowMark: row.why?.kind === "read_failed" ? mark : null,
            })
          : personalAgentActivityDismiss(mark)
        ignored
          .then(() => refreshActivity())
          .catch((err) => {
            returnRow(left)
            toast.error(toErrorMessage(err))
          })
          .finally(() => setBusy(false))
      }}
    >
      {/* The size of every icon at a row's end: their edges line up. */}
      <EyeOff aria-hidden className="size-4" />
    </Button>
  )
}
