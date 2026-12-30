"use client"

/** [Ignore] on a row waiting on the owner, or on failed work they handed to
 *  its assistant: the row as it stands let go of —
 *  out of the list at once (7.4), out of every list and count once the
 *  server keeps it, and back only when it moves on (stuck again, a new
 *  question). A card's row lets go of the card itself, as its own [Ignore]
 *  in the conversation does: its assistant's face and the roster no longer
 *  wait on it either. A row of a piece of the assistant's work lets go of
 *  that work as it stands too — the roster's line of it, and its news card
 *  in the conversation, whose own [Ignore] is this one (`WorkIgnoreButton`).
 *  Back at once if it could not be kept. */

import { useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { EyeOff } from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { useBotId } from "@/contexts/personal-agent-context"
import {
  personalAgentActivityDismiss,
  personalAgentNoticeIgnore,
} from "@/lib/api"
import { readGroups } from "@/lib/activity-groups"
import { toErrorMessage } from "@/lib/app-error"
import { cn } from "@/lib/utils"
import type { ActivityRow } from "@/lib/types"
import {
  leaveRow,
  listOf,
  returnRow,
  rowsCool,
} from "@/stores/personal-agent-activity-leaving-store"
import {
  botKey,
  refreshActivity,
  usePersonalAgentActivity,
  usePersonalAgentActivityView,
} from "@/stores/personal-agent-activity-store"

import { usePageScope } from "../../shared"
import type { RowScope } from "./work-cards"

/** Let go of `row` as it stands, as its [Ignore] does: the card it is (on a
 *  codeg that can), else its mark — with the work it is of, if any. */
function ignoreRow(
  row: ActivityRow,
  can: (capability: string) => boolean
): Promise<void> {
  const mark = row.dismiss ?? ""
  // A card's row lets go of the card itself (its face and the roster with
  // it); one whose pull request can no longer be read waits on that too —
  // the row's own, its mark saying why — so that goes as well (a card
  // ignored already only shows again for it). On a codeg that cannot let
  // go of a card: the row's mark alone. Both kept in one write; refused
  // when the card moved on since the row read it.
  // The work it is of — with its board task as the row read it, when it
  // is a task's row; else as it is now — so the roster's line of it, and
  // its card, let it go too.
  const dispatchId = workOf(row)
  // A watched pull request's row names only its watch: the work it watches.
  const watchId = dispatchId == null ? (row.pr?.watch_id ?? null) : null
  const hand =
    dispatchId != null || watchId != null
      ? {
          dispatchId,
          watchId,
          at:
            dispatchId != null && row.task?.dispatch_id === dispatchId
              ? row.task.updated_at
              : null,
        }
      : null
  const notice = can("card_ignore") ? row.notice : undefined
  if (notice) {
    return personalAgentNoticeIgnore(notice.id, {
      phase: notice.phase ?? null,
      updatedAt: notice.updated_at ?? null,
      rowMark: row.why?.kind === "read_failed" ? mark : null,
      hand,
    })
  }
  return personalAgentActivityDismiss(mark, hand)
}

/** The piece of the assistant's work a row is of: its board task's, its
 *  "today" row's, or its matter's. */
function workOf(row: ActivityRow): number | null {
  return (
    row.task?.dispatch_id ??
    row.today?.dispatch_id ??
    row.item?.dispatch_id ??
    null
  )
}

export function DismissButton({
  row,
  scope,
  group,
  labeled = false,
}: {
  row: ActivityRow
  scope: RowScope
  group: string
  /** Its word after its icon: a line of the row's "More". */
  labeled?: boolean
}) {
  const t = useTranslations("PersonalAgent.feed")
  const [busy, setBusy] = useState(false)
  const mark = row.dismiss
  if (scope.readOnly || scope.mode !== "v2" || !mark) return null
  return (
    <Button
      size={labeled ? "xs" : "icon-xs"}
      variant="ghost"
      className="text-muted-foreground hover:text-foreground"
      disabled={busy}
      title={t("ignoreHint")}
      aria-label={labeled ? undefined : t("ignore")}
      data-pa-row-dismiss={row.key}
      onClick={(e) => {
        // The second click of one meant for a row that just left.
        if (rowsCool(e.detail)) return
        setBusy(true)
        const left = leaveRow(row.key, group, scope.list)
        ignoreRow(row, scope.can)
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
      {labeled ? t("ignore") : null}
    </Button>
  )
}

export type WorkWaitRows = {
  rows: ActivityRow[]
  can: (capability: string) => boolean
}

/** The rows of dispatch `dispatchId` waiting on the owner in `bot`'s last
 *  read activity — each one [Ignore] lets go of — and what that codeg can
 *  do. Without holding a read of its own (the page's list holds one). */
export function useWorkWaitRows(
  bot: number | null,
  dispatchId: number | null
): WorkWaitRows | null {
  const view = usePersonalAgentActivityView(bot)
  return useMemo(() => {
    if (!view || dispatchId == null) return null
    const read = readGroups(view)
    if (read.mode !== "v2") return null
    const rows = (read.rows.needs ?? []).filter(
      (r) => r.dismiss != null && workOf(r) === dispatchId
    )
    return rows.length > 0 ? { rows, can: read.can } : null
  }, [view, dispatchId])
}

/** Whether the owner ignored dispatch `dispatchId` and it still stands as
 *  it did then — as `bot`'s last read activity says (`ignored_work`),
 *  without holding a read of its own (the page's list holds one). */
export function useWorkIgnored(
  bot: number | null,
  dispatchId: number | null
): boolean {
  return usePersonalAgentActivity(
    (s) =>
      dispatchId != null &&
      s.reads[botKey(bot)]?.view?.ignored_work?.includes(dispatchId) === true
  )
}

/** [Ignore] on a piece of work's card in the conversation: what its rows
 *  waiting on the owner say of it let go of as they stand — the same as
 *  their own [Ignore] on the activity, so either is both. Nothing when the
 *  work waits on nobody (ignored already, or nothing to do). */
export function WorkIgnoreButton({
  bot,
  waiting,
  className,
}: {
  bot: number | null
  /** Its rows (`useWorkWaitRows`). */
  waiting: WorkWaitRows | null
  className?: string
}) {
  const t = useTranslations("PersonalAgent.feed")
  const [busy, setBusy] = useState(false)
  if (!waiting) return null
  return (
    <Button
      size="sm"
      // Outlined, as [Stop] beside it: its edge on the card's edge.
      variant="outline"
      className={cn("text-muted-foreground hover:text-foreground", className)}
      disabled={busy}
      title={t("ignoreHint")}
      data-pa-work-ignore
      onClick={() => {
        setBusy(true)
        // Out of the activity at once, as there.
        const list = listOf(bot)
        const left = waiting.rows.map((r) => leaveRow(r.key, "needs", list))
        Promise.all(waiting.rows.map((r) => ignoreRow(r, waiting.can)))
          .then(() => refreshActivity())
          .catch((err) => {
            for (const l of left) returnRow(l)
            toast.error(toErrorMessage(err))
            refreshActivity()
          })
          .finally(() => setBusy(false))
      }}
    >
      <EyeOff aria-hidden />
      {t("ignore")}
    </Button>
  )
}

/** What a row's ask was asked under: a permission's request, a
 *  question's, a plan approval's. */
function askRef(row: ActivityRow): string | null {
  const ask = row.ask
  if (!ask) return null
  if (ask.kind === "permission") return ask.request_id
  if (ask.kind === "question") return ask.question_id
  if (ask.kind === "plan") return ask.approval_id
  return null
}

/** The row of the activity a card in the conversation is — its timeline
 *  row `rowId` (a matter's reminder from another day by its card), or, for
 *  a prompt (its row maybe not loaded, or a copy of it shown where the work
 *  came from), what it was asked under (`askedUnder`) — while it waits on
 *  the owner, in "Needs you" or among the suggestions, in `bot`'s last read
 *  activity; and what that codeg can do. Without holding a read of its own
 *  (the page's list holds one). */
export function useCardWaitRow(
  bot: number | null,
  rowId: number | null,
  askedUnder: string | null = null
): { row: ActivityRow; can: (capability: string) => boolean } | null {
  const view = usePersonalAgentActivityView(bot)
  return useMemo(() => {
    // An older codeg's list (no groups) lets go of no card from here.
    if (!view?.groups || (rowId == null && askedUnder == null)) return null
    const read = readGroups(view)
    if (read.mode !== "v2") return null
    const row = [...(read.rows.needs ?? []), ...read.suggestions].find(
      (r) =>
        r.dismiss != null &&
        ((rowId != null &&
          (r.today?.row_id === rowId || r.card_row_id === rowId)) ||
          (askedUnder != null && askRef(r) === askedUnder))
    )
    return row ? { row, can: read.can } : null
  }, [view, rowId, askedUnder])
}

/** [Ignore] on a card in the conversation: its row in the activity let go
 *  of as it stands — the same as that row's own [Ignore], so either is
 *  both. Nothing while the card waits on nobody (answered, ignored
 *  already) or on a page that only reads. */
export function CardIgnoreButton({
  rowId,
  askedUnder = null,
  shownPhase = null,
  className,
}: {
  /** The card's timeline row (a copy's: the row it is a copy of). */
  rowId: number | null
  /** A prompt's: what it was asked under (`useCardWaitRow`). */
  askedUnder?: string | null
  /** Where the card shows it stands, when its row says too (a forge
   *  action's `approve` / `unknown`): none while the two differ — the card
   *  not yet drawn as it is now, its [Ignore] would let go of what the
   *  owner has not seen. */
  shownPhase?: string | null
  className?: string
}) {
  const t = useTranslations("PersonalAgent.feed")
  const bot = useBotId()
  const { readOnly } = usePageScope()
  const waiting = useCardWaitRow(bot, rowId, askedUnder)
  const [busy, setBusy] = useState(false)
  if (readOnly || !waiting) return null
  const rowPhase = waiting.row.notice?.phase
  if (shownPhase != null && rowPhase != null && rowPhase !== shownPhase)
    return null
  return (
    <Button
      size="icon-sm"
      variant="ghost"
      className={cn(
        "ms-auto -me-1 text-muted-foreground hover:text-foreground",
        className
      )}
      disabled={busy}
      title={t("ignoreHint")}
      aria-label={t("ignore")}
      data-pa-card-ignore
      onClick={() => {
        setBusy(true)
        // Out of the activity at once, as from there; its suggestions
        // leave from "needs you", where they show.
        const left = leaveRow(waiting.row.key, "needs", listOf(bot))
        ignoreRow(waiting.row, waiting.can)
          .then(() => refreshActivity())
          .catch((err) => {
            returnRow(left)
            toast.error(toErrorMessage(err))
          })
          .finally(() => setBusy(false))
      }}
    >
      {busy ? (
        <SyncedSpinner small className="size-3.5" />
      ) : (
        <EyeOff aria-hidden />
      )}
    </Button>
  )
}
