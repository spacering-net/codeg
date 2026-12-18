"use client"

import { useState } from "react"
import {
  FileCode2,
  FileImage,
  FileText,
  FolderGit2,
  MoreHorizontal,
  Pencil,
  Pin,
  PinOff,
  SquarePen,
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
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import {
  deleteConversation,
  updateConversationPinned,
  updateConversationTitle,
} from "@/lib/api"
import { formatConversationTitle } from "@/lib/conversation-title"
import { useConversationExport } from "@/components/conversations/use-conversation-export"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import { forgetInboxItem } from "@/stores/inbox-store"
import { useTabActions, type TabItem } from "@/stores/tab-store"

import { MobileActionSheet, type MobileAction } from "../mobile-action-sheet"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTopBar } from "../mobile-top-bar"

const ICON_BUTTON =
  "inline-flex size-10 items-center justify-center rounded-full text-muted-foreground hover:bg-muted active:bg-muted"

/**
 * A conversation's header on the phone: back, its title over its folder,
 * "files & changes", and "⋯" — new conversation here, rename, pin, export,
 * delete (the desktop header's menu and the panel's export, which a phone
 * cannot right-click for; the session details are the first tab of
 * "files & changes"). A draft has only its
 * title until its first message makes it a conversation.
 */
export function MobileConversationTopBar({
  tab,
  onBack,
}: {
  tab: TabItem
  onBack: () => void
}) {
  const t = useTranslations("Mobile.conversation")
  const nav = useMobileNavigator()
  const id = tab.conversationId
  const summary = useAppWorkspaceStore((s) =>
    id == null ? undefined : s.conversations.find((c) => c.id === id)
  )
  const folderName = useAppWorkspaceStore(
    (s) => s.allFolders.find((f) => f.id === tab.folderId)?.name ?? null
  )
  const updateConversationLocal = useAppWorkspaceStore(
    (s) => s.updateConversationLocal
  )
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )
  const { closeTab } = useTabActions()
  const tConv = useTranslations("Folder.conversation")
  const { exportMarkdown, exportHtml, exportImage } = useConversationExport(id)
  // As the desktop's menu: once the transcript is loaded.
  const canExport = useConversationRuntimeStore(
    (s) => id != null && s.byConversationId.get(id)?.detail != null
  )

  const [sheetOpen, setSheetOpen] = useState(false)
  const [renaming, setRenaming] = useState<{
    id: number
    value: string
  } | null>(null)
  const [deleting, setDeleting] = useState<{
    id: number
    tabId: string
  } | null>(null)

  const rawTitle = summary?.title ?? tab.title
  const title =
    id == null
      ? t("newTitle")
      : formatConversationTitle(rawTitle) || t("untitled")
  const subtitle = tab.isChat ? t("chat") : folderName
  const pinned = summary?.pinned_at != null

  const actions: MobileAction[] =
    id == null
      ? []
      : [
          {
            key: "new",
            label: t("newConversation"),
            icon: SquarePen,
            onSelect: () =>
              nav.push(
                tab.isChat
                  ? { v: "new", folderId: null, chat: true }
                  : { v: "new", folderId: tab.folderId, chat: false }
              ),
          },
          {
            key: "rename",
            label: t("rename"),
            icon: Pencil,
            onSelect: () => setRenaming({ id, value: rawTitle ?? "" }),
          },
          ...(summary
            ? [
                {
                  key: "pin",
                  label: pinned ? t("unpin") : t("pin"),
                  icon: pinned ? PinOff : Pin,
                  onSelect: () => {
                    updateConversationLocal(id, {
                      pinned_at: pinned ? null : new Date().toISOString(),
                    })
                    updateConversationPinned(id, !pinned).catch((err) => {
                      console.error("[MobileConversation] pin:", err)
                      void refreshConversations()
                    })
                  },
                },
              ]
            : []),
          ...(canExport
            ? [
                {
                  key: "export-image",
                  label: tConv("exportImage"),
                  icon: FileImage,
                  onSelect: () => void exportImage(),
                },
                {
                  key: "export-markdown",
                  label: tConv("exportMarkdown"),
                  icon: FileText,
                  onSelect: () => void exportMarkdown(),
                },
                {
                  key: "export-html",
                  label: tConv("exportHtml"),
                  icon: FileCode2,
                  onSelect: () => void exportHtml(),
                },
              ]
            : []),
          {
            key: "delete",
            label: t("delete"),
            icon: Trash2,
            destructive: true,
            onSelect: () => setDeleting({ id, tabId: tab.id }),
          },
        ]

  const rename = async (target: { id: number; value: string }) => {
    const next = target.value.trim()
    setRenaming(null)
    if (!next || next === rawTitle) return
    try {
      await updateConversationTitle(target.id, next)
      void refreshConversations()
    } catch (err) {
      console.error("[MobileConversation] rename:", err)
      toast.error(t("renameFailed"))
    }
  }

  const remove = async (target: { id: number; tabId: string }) => {
    try {
      await deleteConversation(target.id)
    } catch (err) {
      console.error("[MobileConversation] delete:", err)
      toast.error(t("deleteFailed"))
      return
    }
    forgetInboxItem(target.id)
    onBack()
    // Not offered for reopening: the conversation is gone.
    closeTab(target.tabId, { recordForReopen: false })
    void refreshConversations()
  }

  return (
    <>
      <MobileTopBar
        title={title}
        subtitle={subtitle}
        onBack={onBack}
        actions={
          id == null ? null : (
            <>
              <button
                type="button"
                aria-label={t("files")}
                className={ICON_BUTTON}
                onClick={() => nav.push({ v: "files", id, t: "changes" })}
              >
                <FolderGit2 className="size-5" aria-hidden />
              </button>
              <button
                type="button"
                aria-label={t("more")}
                className={ICON_BUTTON}
                onClick={() => setSheetOpen(true)}
              >
                <MoreHorizontal className="size-5" aria-hidden />
              </button>
            </>
          )
        }
      />
      <MobileActionSheet
        open={sheetOpen}
        onOpenChange={setSheetOpen}
        title={title}
        actions={actions}
      />
      <Dialog
        open={renaming !== null}
        onOpenChange={(open) => {
          if (!open) setRenaming(null)
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("renameTitle")}</DialogTitle>
          </DialogHeader>
          <form
            onSubmit={(e) => {
              e.preventDefault()
              if (renaming) void rename(renaming)
            }}
          >
            <Input
              autoFocus
              value={renaming?.value ?? ""}
              onChange={(e) =>
                setRenaming((prev) =>
                  prev ? { ...prev, value: e.target.value } : prev
                )
              }
            />
            <DialogFooter className="mt-4">
              <Button
                type="button"
                variant="outline"
                onClick={() => setRenaming(null)}
              >
                {t("cancel")}
              </Button>
              <Button type="submit">{t("save")}</Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
      <AlertDialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (!open) setDeleting(null)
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
                if (deleting) void remove(deleting)
              }}
            >
              {t("delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
