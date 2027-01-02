"use client"

import { useMemo, useState } from "react"
import {
  Bot,
  CircleCheckBig,
  FileCode2,
  FileImage,
  FileText,
  MoreHorizontal,
  PanelRight,
  Pencil,
  Pin,
  PinOff,
  RotateCcw,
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
import { useCollabTree } from "@/hooks/use-collab-tree"
import { useKeptWorktreesNotice } from "@/hooks/use-kept-worktrees-notice"
import { collabAgentsOf } from "@/lib/collab"
import { formatConversationTitle } from "@/lib/conversation-title"
import { cn } from "@/lib/utils"
import {
  hasExportableTranscript,
  useConversationExport,
} from "@/components/conversations/use-conversation-export"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime-store"
import { forgetInboxItem } from "@/stores/inbox-store"
import { useTabActions, type TabItem } from "@/stores/tab-store"

import { MobileActionSheet, type MobileAction } from "../mobile-action-sheet"
import { MOBILE_ICON_BUTTON } from "../mobile-metrics"
import { useMobileNavigator } from "../mobile-navigator"
import { MobileTerminalButton } from "../mobile-terminal-drawer"
import { MobileTopBar } from "../mobile-top-bar"
import { setConversationCompleted } from "../rows/set-conversation-completed"
import { MobileFilesDrawer } from "./mobile-files-drawer"
import { MobileSubAgentsSheet } from "./mobile-sub-agents-sheet"

/** The header's buttons: the back button's (`mobile-metrics`). */
const ICON_BUTTON = MOBILE_ICON_BUTTON

/**
 * A conversation's header on the phone: back, its title (where it is — the
 * project and branch — is the input box's to show), "files & changes" (a
 * drawer from the side, its terminal one of its tabs), and "⋯" — new
 * conversation here, the agents it started (when it did), rename, pin, mark
 * completed, export, delete (the desktop header's menu and the panel's export,
 * which a phone cannot right-click for; the session details are the first tab
 * of "files & changes"). A draft has the same buttons, its "⋯" off until its
 * first message makes it a conversation.
 */
export function MobileConversationTopBar({
  tab,
  workingDir,
  onBack,
  filesOpen,
  onFilesOpenChange,
  filesPinned = null,
  onFilesPinnedChange,
}: {
  tab: TabItem
  /** Where its terminal opens: the conversation's working directory — a
   *  chat's, its own hidden folder. None (an unsent chat): where any other
   *  screen's terminal opens. */
  workingDir: string | null
  onBack: () => void
  /** "Files & changes" is open (the host's to know: it covers the
   *  conversation). */
  filesOpen: boolean
  onFilesOpenChange: (open: boolean) => void
  /** With the room to pin "files & changes" beside the conversation (a
   *  tablet): whether it is — the button pins it, no drawer. `null`: no
   *  room, the drawer. */
  filesPinned?: boolean | null
  onFilesPinnedChange?: (pinned: boolean) => void
}) {
  const t = useTranslations("Mobile.conversation")
  const nav = useMobileNavigator()
  const id = tab.conversationId
  const summary = useAppWorkspaceStore((s) =>
    id == null ? undefined : s.conversations.find((c) => c.id === id)
  )
  const updateConversationLocal = useAppWorkspaceStore(
    (s) => s.updateConversationLocal
  )
  const refreshConversations = useAppWorkspaceStore(
    (s) => s.refreshConversations
  )
  const { closeTab } = useTabActions()
  const tellKeptWorktrees = useKeptWorktreesNotice()
  // The lists leave sub-conversations out: this is the way to them.
  const tree = useCollabTree(id)
  const subAgents = useMemo(
    () => (id == null ? [] : collabAgentsOf(tree, id)),
    [tree, id]
  )
  // Of the conversation it was opened on: another one shown closes it.
  const [subAgentsOf, setSubAgentsOf] = useState<number | null>(null)
  if (subAgentsOf !== null && subAgentsOf !== id) setSubAgentsOf(null)
  const tConv = useTranslations("Folder.conversation")
  const tCard = useTranslations("Folder.conversationCard")
  const runtimeId = tab.runtimeConversationId ?? id
  const { exportMarkdown, exportHtml, exportImage } = useConversationExport(
    id,
    runtimeId
  )
  // As the desktop's menu: once the transcript is loaded.
  const canExport = useConversationRuntimeStore(
    (s) =>
      id != null &&
      runtimeId != null &&
      hasExportableTranscript(s.byConversationId.get(runtimeId))
  )

  const [sheetOpen, setSheetOpen] = useState(false)
  // Mounted from the first time it is asked for: until then nothing here
  // reads the panel.
  const [filesMounted, setFilesMounted] = useState(false)
  if (filesOpen && !filesMounted) setFilesMounted(true)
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
  const pinned = summary?.pinned_at != null
  const completed = summary?.status === "completed"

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
          ...(subAgents.length > 0
            ? [
                {
                  key: "sub-agents",
                  label: t("subAgents", { count: subAgents.length }),
                  icon: Bot,
                  onSelect: () => setSubAgentsOf(id),
                },
              ]
            : []),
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
                {
                  key: "completed",
                  label: completed ? tCard("reopen") : tCard("markCompleted"),
                  icon: completed ? RotateCcw : CircleCheckBig,
                  onSelect: () => setConversationCompleted(id, !completed),
                },
              ]
            : []),
          ...(canExport
            ? [
                {
                  key: "export-image",
                  label: tConv("exportImage"),
                  group: "export",
                  groupTitle: tConv("exportConversation"),
                  icon: FileImage,
                  onSelect: () => void exportImage(),
                },
                {
                  key: "export-markdown",
                  label: tConv("exportMarkdown"),
                  group: "export",
                  groupTitle: tConv("exportConversation"),
                  icon: FileText,
                  onSelect: () => void exportMarkdown(),
                },
                {
                  key: "export-html",
                  label: tConv("exportHtml"),
                  group: "export",
                  groupTitle: tConv("exportConversation"),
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
            group: "delete",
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
      tellKeptWorktrees([await deleteConversation(target.id)])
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
        onBack={onBack}
        actions={
          // A draft has them too: its folder's files and changes, and a
          // "⋯" that has nothing to act on until its first message.
          <>
            <MobileTerminalButton
              workingDir={workingDir}
              folderId={tab.folderId}
            />
            <button
              type="button"
              aria-label={t("files")}
              aria-pressed={filesPinned ?? undefined}
              className={cn(ICON_BUTTON, filesPinned && "bg-muted")}
              onClick={() =>
                filesPinned === null
                  ? onFilesOpenChange(true)
                  : onFilesPinnedChange?.(!filesPinned)
              }
            >
              <PanelRight className="size-5 rtl:-scale-x-100" aria-hidden />
            </button>
            <button
              type="button"
              aria-label={t("more")}
              disabled={id == null}
              className={cn(ICON_BUTTON, "disabled:opacity-40")}
              onClick={() => setSheetOpen(true)}
            >
              <MoreHorizontal className="size-5" aria-hidden />
            </button>
          </>
        }
      />
      <MobileActionSheet
        open={sheetOpen}
        onOpenChange={setSheetOpen}
        title={title}
        actions={actions}
      />
      <MobileSubAgentsSheet
        open={subAgentsOf !== null}
        onOpenChange={(open) => {
          if (!open) setSubAgentsOf(null)
        }}
        agents={subAgents}
      />
      {filesMounted ? (
        <MobileFilesDrawer
          open={filesOpen}
          onOpenChange={onFilesOpenChange}
          workingDir={workingDir}
        />
      ) : null}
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
