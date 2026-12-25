"use client"

import { useState } from "react"
import {
  Check,
  CircleCheckBig,
  ExternalLink,
  Pin,
  PinOff,
  RotateCcw,
  Trash2,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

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
import {
  deleteConversation,
  markConversationRead,
  updateConversationPinned,
} from "@/lib/api"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { formatConversationTitle } from "@/lib/conversation-title"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  forgetInboxItem,
  markInboxItemRead,
  useInboxStore,
} from "@/stores/inbox-store"
import { useTabActions } from "@/stores/tab-store"

import { MobileActionSheet, type MobileAction } from "../mobile-action-sheet"
import { useMobileNavActions } from "../mobile-navigator"
import type { ConversationRowData } from "./conversation-row"
import { setConversationCompleted } from "./set-conversation-completed"
import { useMoveToAccount } from "./use-move-to-account"

/**
 * What a long press on a conversation row offers: open it, mark its unseen
 * end read, pin or unpin it, mark it completed or open it again, move it to
 * another account, delete it (after asking).
 */
export function ConversationRowMenu({
  row,
  onClose,
}: {
  row: ConversationRowData | null
  onClose: () => void
}) {
  const t = useTranslations("Mobile")
  const tCard = useTranslations("Folder.conversationCard")
  const { push } = useMobileNavActions()
  const updateConversationLocal = useAppWorkspaceStore(
    (s) => s.updateConversationLocal
  )
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )
  const { closeConversationTab } = useTabActions()
  // The sheet keeps showing the row it was opened on while it closes.
  const [shown, setShown] = useState<ConversationRowData | null>(row)
  if (row !== null && row !== shown) setShown(row)
  const [deleting, setDeleting] = useState<ConversationRowData | null>(null)
  const moveToAccount = useMoveToAccount(shown?.id ?? null)

  const markRead = async (target: ConversationRowData) => {
    const item = useInboxStore
      .getState()
      .summary?.items.find((i) => i.conversation_id === target.id)
    try {
      if (item) {
        await markInboxItemRead(item)
      } else if (target.turnEndedAt != null) {
        await markConversationRead(target.id, target.turnEndedAt)
        useAppWorkspaceStore
          .getState()
          .applyConversationRead(target.id, target.turnEndedAt)
      }
    } catch {
      toast.error(t("conversations.markReadFailed"))
    }
  }

  const togglePin = (target: ConversationRowData) => {
    updateConversationLocal(target.id, {
      pinned_at: target.pinned ? null : new Date().toISOString(),
    })
    updateConversationPinned(target.id, !target.pinned).catch((err) => {
      console.error("[MobileRow] pin:", err)
      void refreshConversations()
    })
  }

  const remove = async (target: ConversationRowData) => {
    try {
      await deleteConversation(target.id)
    } catch (err) {
      console.error("[MobileRow] delete failed:", err)
      toast.error(t("conversations.deleteFailed"))
      return
    }
    forgetInboxItem(target.id)
    closeConversationTab(target.folderId, target.id, target.agentType)
    void refreshConversations()
  }

  // The confirmation opens as the sheet closes (one tap), so it takes over
  // the entry the sheet held: the next back closes it, not the page.
  useHistoryBackDismiss(deleting !== null, () => setDeleting(null))

  const actions: MobileAction[] = shown
    ? [
        {
          key: "open",
          label: t("conversations.open"),
          icon: ExternalLink,
          onSelect: () => push({ v: "conv", id: shown.id }),
        },
        ...(shown.unread && shown.turnEndedAt != null
          ? [
              {
                key: "read",
                label: t("conversations.markRead"),
                icon: Check,
                onSelect: () => void markRead(shown),
              },
            ]
          : []),
        {
          key: "pin",
          label: shown.pinned ? t("conversation.unpin") : t("conversation.pin"),
          icon: shown.pinned ? PinOff : Pin,
          onSelect: () => togglePin(shown),
        },
        {
          key: "completed",
          label: shown.completed ? tCard("reopen") : tCard("markCompleted"),
          icon: shown.completed ? RotateCcw : CircleCheckBig,
          onSelect: () => setConversationCompleted(shown.id, !shown.completed),
        },
        ...(moveToAccount.action ? [moveToAccount.action] : []),
        {
          key: "delete",
          label: t("conversations.delete"),
          icon: Trash2,
          destructive: true,
          // Set off from the rest, as in the conversation's own "⋯".
          group: "delete",
          onSelect: () => setDeleting(shown),
        },
      ]
    : []

  return (
    <>
      <MobileActionSheet
        open={row !== null}
        onOpenChange={(open) => {
          if (!open) onClose()
        }}
        title={
          formatConversationTitle(shown?.title) || t("conversations.untitled")
        }
        actions={actions}
      />
      {moveToAccount.dialog}
      <AlertDialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (!open) setDeleting(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("conversations.deleteTitle")}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("conversations.deleteText")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("conversations.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              onClick={() => {
                if (deleting) void remove(deleting)
              }}
            >
              {t("conversations.delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
