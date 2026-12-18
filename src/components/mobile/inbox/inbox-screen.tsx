"use client"

import { useMemo, useState } from "react"
import {
  Check,
  ExternalLink,
  Inbox as InboxIcon,
  MoreHorizontal,
  Trash2,
} from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import { UnreadDot } from "@/components/conversations/unread-dot"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { deleteConversation } from "@/lib/api"
import { formatTimeAgo } from "@/lib/relative-time"
import type { InboxBucket, InboxItem } from "@/lib/types"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  INBOX_BUCKETS,
  forgetInboxItem,
  markInboxItemRead,
  refreshInbox,
  useInboxStore,
} from "@/stores/inbox-store"
import { useTabActions } from "@/stores/tab-store"

import { MobileActionSheet, type MobileAction } from "../mobile-action-sheet"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"

/**
 * The first tab (plan §6.1): what waits on you, what runs, and the turns
 * that ended unseen — cancelled ones (failed or stopped, one bucket) and
 * finished ones. A row opens its conversation; nothing is approved from
 * here, so the request cards stay the conversation's own. Finished rows
 * have "⋯": open, mark read (archive), delete.
 */
export function InboxScreen() {
  const t = useTranslations("Mobile")
  const summary = useInboxStore((s) => s.summary)
  const failed = useInboxStore((s) => s.failed)
  const [acting, setActing] = useState<InboxItem | null>(null)
  const [deleting, setDeleting] = useState<InboxItem | null>(null)

  const groups = useMemo(() => {
    const by = new Map<InboxBucket, InboxItem[]>()
    for (const item of summary?.items ?? []) {
      const list = by.get(item.bucket)
      if (list) list.push(item)
      else by.set(item.bucket, [item])
    }
    return INBOX_BUCKETS.flatMap((bucket) => {
      const items = by.get(bucket)
      return items ? [{ bucket, items }] : []
    })
  }, [summary])

  return (
    <>
      <MobileTopBar title={t("tabs.inbox")} />
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
        {summary === null ? (
          failed ? (
            <div className="flex flex-col items-center gap-3 px-6 py-16 text-center text-sm text-muted-foreground">
              <p>{t("inbox.loadFailed")}</p>
              <Button
                size="sm"
                variant="secondary"
                onClick={() => void refreshInbox()}
              >
                {t("inbox.retry")}
              </Button>
            </div>
          ) : null
        ) : groups.length === 0 ? (
          <div className="flex flex-col items-center gap-2 px-6 py-16 text-center text-sm text-muted-foreground">
            <InboxIcon className="size-8 opacity-40" aria-hidden />
            <p>{t("inbox.empty")}</p>
          </div>
        ) : (
          groups.map(({ bucket, items }) => (
            <section key={bucket} aria-label={t(`inbox.groups.${bucket}`)}>
              <h2 className="sticky top-0 z-10 flex items-center gap-1.5 bg-background/95 px-4 pt-3 pb-1.5 text-xs font-medium text-muted-foreground backdrop-blur">
                {t(`inbox.groups.${bucket}`)}
                <span className="tabular-nums">{items.length}</span>
              </h2>
              <ul>
                {items.map((item) => (
                  <InboxRow
                    key={item.conversation_id}
                    item={item}
                    onMore={setActing}
                  />
                ))}
              </ul>
            </section>
          ))
        )}
      </div>
      <InboxRowActions
        item={acting}
        onClose={() => setActing(null)}
        onDelete={setDeleting}
      />
      <DeleteConfirm item={deleting} onClose={() => setDeleting(null)} />
    </>
  )
}

const TITLE_FALLBACK_KEY = "inbox.untitled"

function useFolderName(folderId: number): string | null {
  return useAppWorkspaceStore(
    (s) => s.folders.find((f) => f.id === folderId)?.name ?? null
  )
}

function InboxRow({
  item,
  onMore,
}: {
  item: InboxItem
  onMore: (item: InboxItem) => void
}) {
  const t = useTranslations("Mobile")
  const nav = useMobileNavigator()
  const folderName = useFolderName(item.folder_id)
  const finished = item.bucket === "cancelled" || item.bucket === "done"
  const title = item.title?.trim() || t(TITLE_FALLBACK_KEY)

  return (
    <li className="flex items-stretch border-b border-border/40">
      <button
        type="button"
        onClick={() => nav.push({ v: "conv", id: item.conversation_id })}
        className="flex min-w-0 flex-1 items-start gap-3 py-3 ps-4 pe-2 text-start active:bg-muted"
      >
        <AgentIcon
          agentType={item.agent_type}
          className="mt-0.5 size-5 shrink-0"
        />
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-2">
            <span
              className={cn(
                "min-w-0 flex-1 truncate text-sm",
                item.unread ? "font-semibold" : "font-medium"
              )}
            >
              {title}
            </span>
            <RowTime item={item} />
          </span>
          <RowDetail item={item} />
          {folderName ? (
            <span className="mt-0.5 block truncate text-xs text-muted-foreground">
              {folderName}
            </span>
          ) : null}
        </span>
        {item.unread && finished ? (
          <UnreadDot label={t("inbox.unread")} className="mt-1.5" />
        ) : null}
      </button>
      {finished ? (
        <button
          type="button"
          aria-label={t("inbox.more")}
          onClick={() => onMore(item)}
          className="inline-flex w-11 shrink-0 items-center justify-center text-muted-foreground active:bg-muted"
        >
          <MoreHorizontal className="size-5" aria-hidden />
        </button>
      ) : null}
    </li>
  )
}

/** When the row last moved: the wait began, the turn started, the turn
 *  ended. */
function RowTime({ item }: { item: InboxItem }) {
  const locale = useLocale()
  const now = useNow(30_000)
  const at =
    item.bucket === "needs_you" && item.blocking
      ? Date.parse(item.blocking.since)
      : item.bucket === "running" && item.running_since
        ? Date.parse(item.running_since)
        : (item.turn_ended_at ?? Date.parse(item.updated_at))
  if (!Number.isFinite(at)) return null
  return (
    <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
      {formatTimeAgo(at, now, locale)}
    </span>
  )
}

type BlockingKind = "permission" | "question" | "plan" | "other"

function blockingKindOf(kind: string): BlockingKind {
  return kind === "permission" || kind === "question" || kind === "plan"
    ? kind
    : "other"
}

function RowDetail({ item }: { item: InboxItem }) {
  const t = useTranslations("Mobile.inbox")
  const extra: string[] = []
  if (item.pending_count > 0)
    extra.push(t("morePending", { count: item.pending_count }))
  if (item.child_count > 0)
    extra.push(t("children", { count: item.child_count }))

  let lead: string
  let body: string | null = null
  let mono = false
  if (item.bucket === "needs_you" && item.blocking) {
    lead = t(`blocking.${blockingKindOf(item.blocking.kind)}`)
    body = item.blocking.preview || null
    mono = item.blocking.kind === "permission"
  } else if (item.bucket === "running") {
    lead = t("running")
  } else if (item.bucket === "cancelled") {
    lead = t("cancelled")
    body = item.last_error
  } else {
    lead = t("done")
  }

  return (
    <span className="mt-0.5 flex min-w-0 items-baseline gap-1 text-xs text-muted-foreground">
      <span
        className={cn(
          "shrink-0",
          item.bucket === "needs_you" && "font-medium text-amber-600",
          item.bucket === "cancelled" && "text-destructive"
        )}
      >
        {lead}
      </span>
      {body ? (
        <span className={cn("min-w-0 truncate", mono && "font-mono")}>
          {body}
        </span>
      ) : null}
      {extra.length > 0 ? (
        <span className="ms-auto shrink-0 ps-1">{extra.join(" · ")}</span>
      ) : null}
    </span>
  )
}

function InboxRowActions({
  item,
  onClose,
  onDelete,
}: {
  item: InboxItem | null
  onClose: () => void
  onDelete: (item: InboxItem) => void
}) {
  const t = useTranslations("Mobile")
  const nav = useMobileNavigator()
  // The sheet keeps showing the row it was opened on while it closes.
  const [shown, setShown] = useState<InboxItem | null>(item)
  if (item !== null && item !== shown) setShown(item)

  const actions: MobileAction[] = shown
    ? [
        {
          key: "open",
          label: t("inbox.open"),
          icon: ExternalLink,
          onSelect: () => nav.push({ v: "conv", id: shown.conversation_id }),
        },
        ...(shown.turn_ended_at != null
          ? [
              {
                key: "read",
                label: t("inbox.markRead"),
                icon: Check,
                onSelect: () => {
                  markInboxItemRead(shown).catch(() =>
                    toast.error(t("inbox.markReadFailed"))
                  )
                },
              },
            ]
          : []),
        {
          key: "delete",
          label: t("inbox.delete"),
          icon: Trash2,
          destructive: true,
          onSelect: () => onDelete(shown),
        },
      ]
    : []

  return (
    <MobileActionSheet
      open={item !== null}
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      title={shown?.title?.trim() || t(TITLE_FALLBACK_KEY)}
      actions={actions}
    />
  )
}

function DeleteConfirm({
  item,
  onClose,
}: {
  item: InboxItem | null
  onClose: () => void
}) {
  const t = useTranslations("Mobile.inbox")
  const { closeConversationTab } = useTabActions()
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )

  const confirm = async (target: InboxItem) => {
    try {
      await deleteConversation(target.conversation_id)
    } catch (err) {
      console.error("[Inbox] delete failed:", err)
      toast.error(t("deleteFailed"))
      return
    }
    forgetInboxItem(target.conversation_id)
    closeConversationTab(
      target.folder_id,
      target.conversation_id,
      target.agent_type
    )
    void refreshConversations()
  }

  return (
    <AlertDialog
      open={item !== null}
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <AlertDialogContent size="sm">
        <AlertDialogHeader>
          <AlertDialogTitle>{t("deleteTitle")}</AlertDialogTitle>
          <AlertDialogDescription>{t("deleteText")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            onClick={() => {
              if (item) void confirm(item)
            }}
          >
            {t("delete")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
