"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { Loader2, Save, Trash2 } from "lucide-react"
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
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { Textarea } from "@/components/ui/textarea"
import {
  quickMessagesCreate,
  quickMessagesDelete,
  quickMessagesList,
  quickMessagesReorder,
  quickMessagesUpdate,
} from "@/lib/api"
import type { QuickMessage } from "@/lib/types"
import { toErrorMessage } from "@/lib/app-error"

import {
  QuickMessagesLayout,
  type QuickMessagesParts,
} from "./quick-messages/quick-messages-parts"
import { renderQuickMessagesSplitLayout } from "./quick-messages/quick-messages-split-layout"

export interface QuickMessagesSettingsProps {
  /**
   * The message shown in the editor, when the owner keeps it (given, even
   * `null`): the page then never picks one itself — not the first on load,
   * nor a neighbour after a delete — and an id that names no message is the
   * owner's to drop. Left out, the page keeps its own selection.
   */
  selectedId?: number | null
  /** A message was picked (a click, or one just created). */
  onSelect?: (id: number) => void
  /** Lays the page out from its parts; the desktop's side-by-side list and
   *  editor (`renderQuickMessagesSplitLayout`) by default. */
  renderLayout?: (parts: QuickMessagesParts) => ReactNode
}

/** The stored text the editor was last filled from. */
interface Seed {
  id: number
  title: string
  content: string
}

export function QuickMessagesSettings({
  selectedId: controlledSelectedId,
  onSelect,
  renderLayout = renderQuickMessagesSplitLayout,
}: QuickMessagesSettingsProps = {}) {
  const t = useTranslations("QuickMessagesSettings")
  const controlled = controlledSelectedId !== undefined

  const [messages, setMessages] = useState<QuickMessage[]>([])
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [ownSelectedId, setOwnSelectedId] = useState<number | null>(null)
  const selectedId = controlled ? controlledSelectedId : ownSelectedId
  const [searchQuery, setSearchQuery] = useState("")

  const [draftTitle, setDraftTitle] = useState("")
  const [draftContent, setDraftContent] = useState("")
  const [saving, setSaving] = useState(false)
  const [creating, setCreating] = useState(false)
  const [createdId, setCreatedId] = useState<number | null>(null)
  const [deleteTargetId, setDeleteTargetId] = useState<number | null>(null)
  const [deleting, setDeleting] = useState(false)

  const [reordering, setReordering] = useState(false)
  const pendingOrderRef = useRef<number[] | null>(null)

  const titleInputRef = useRef<HTMLInputElement | null>(null)

  const refresh = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const list = await quickMessagesList()
      setMessages(list)
    } catch (err) {
      const message = toErrorMessage(err)
      setLoadError(message)
      setMessages([])
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- initial list fetch; the loader flips its loading flag first
    refresh().catch((err) => {
      console.error("[QuickMessagesSettings] initial refresh failed:", err)
    })
  }, [refresh])

  const select = useCallback(
    (id: number) => {
      setOwnSelectedId(id)
      onSelect?.(id)
    },
    [onSelect]
  )

  const selectedMessage = useMemo(
    () => messages.find((m) => m.id === selectedId) ?? null,
    [messages, selectedId]
  )

  // Re-seed the editor when another message is selected or the selected
  // one's stored text changes (a save) — not when the list is merely
  // re-ordered, and not when nothing is selected for a while (the phone's
  // list between visits to an editor): its unsaved text waits for it.
  // Adjusted while rendering; both start empty, so mount needs none.
  const [seed, setSeed] = useState<Seed | null>(null)
  if (
    selectedMessage &&
    (seed === null ||
      seed.id !== selectedMessage.id ||
      seed.title !== selectedMessage.title ||
      seed.content !== selectedMessage.content)
  ) {
    setSeed({
      id: selectedMessage.id,
      title: selectedMessage.title,
      content: selectedMessage.content,
    })
    setDraftTitle(selectedMessage.title)
    setDraftContent(selectedMessage.content)
  }

  // Fall back to the first message whenever nothing is selected — unless the
  // owner keeps the selection.
  if (!controlled && ownSelectedId === null && messages.length > 0) {
    setOwnSelectedId(messages[0].id)
  }

  // A message just created is selected once the list holding it is
  // committed, so an owner that shows it (the phone's editor) finds it.
  useEffect(() => {
    if (createdId === null) return
    /* eslint-disable react-hooks/set-state-in-effect -- a one-shot hand-off once the created message is in the list */
    setCreatedId(null)
    select(createdId)
    /* eslint-enable react-hooks/set-state-in-effect */
    requestAnimationFrame(() => {
      titleInputRef.current?.focus()
    })
  }, [createdId, select])

  const filteredMessages = useMemo(() => {
    const q = searchQuery.trim().toLowerCase()
    if (!q) return messages
    return messages.filter(
      (m) =>
        m.title.toLowerCase().includes(q) || m.content.toLowerCase().includes(q)
    )
  }, [messages, searchQuery])

  const isDirty = useMemo(() => {
    if (!selectedMessage) return false
    return (
      draftTitle !== selectedMessage.title ||
      draftContent !== selectedMessage.content
    )
  }, [selectedMessage, draftTitle, draftContent])

  const persistReorder = useCallback(
    async (ids: number[]) => {
      if (ids.length === 0) return
      setReordering(true)
      try {
        await quickMessagesReorder(ids)
      } catch (err) {
        const message = toErrorMessage(err)
        toast.error(t("toasts.saveOrderFailed"), { description: message })
        await refresh()
      } finally {
        setReordering(false)
      }
    },
    [refresh, t]
  )

  const handleReorder = useCallback((next: QuickMessage[]) => {
    const reordered = next.map((m, index) => ({ ...m, sort_order: index }))
    setMessages(reordered)
    pendingOrderRef.current = reordered.map((m) => m.id)
  }, [])

  const commitReorder = useCallback(() => {
    const order = pendingOrderRef.current
    pendingOrderRef.current = null
    if (order && !reordering) {
      persistReorder(order).catch((err) => {
        console.error("[QuickMessagesSettings] reorder failed:", err)
      })
    }
  }, [persistReorder, reordering])

  const handleCreate = useCallback(async () => {
    setCreating(true)
    try {
      const created = await quickMessagesCreate({ title: "", content: "" })
      setMessages((prev) => [...prev, created])
      setCreatedId(created.id)
      toast.success(t("toasts.created"))
    } catch (err) {
      const message = toErrorMessage(err)
      toast.error(t("toasts.createFailed"), { description: message })
    } finally {
      setCreating(false)
    }
  }, [t])

  const create = useCallback(() => {
    handleCreate().catch((err) => {
      console.error("[QuickMessagesSettings] create failed:", err)
    })
  }, [handleCreate])

  const handleSave = useCallback(async () => {
    if (!selectedMessage) return
    setSaving(true)
    try {
      const updated = await quickMessagesUpdate({
        id: selectedMessage.id,
        title: draftTitle,
        content: draftContent,
      })
      setMessages((prev) =>
        prev.map((m) => (m.id === updated.id ? updated : m))
      )
      toast.success(t("toasts.saved"))
    } catch (err) {
      const message = toErrorMessage(err)
      toast.error(t("toasts.saveFailed"), { description: message })
    } finally {
      setSaving(false)
    }
  }, [selectedMessage, draftTitle, draftContent, t])

  const handleDelete = useCallback(async () => {
    if (deleteTargetId === null) return
    const target = deleteTargetId
    setDeleting(true)
    try {
      await quickMessagesDelete(target)
      setMessages((prev) => prev.filter((m) => m.id !== target))
      // Its own selection falls back to the first message left; a kept one
      // is the owner's to drop.
      if (ownSelectedId === target) setOwnSelectedId(null)
      toast.success(t("toasts.deleted"))
      setDeleteTargetId(null)
    } catch (err) {
      const message = toErrorMessage(err)
      toast.error(t("toasts.deleteFailed"), { description: message })
    } finally {
      setDeleting(false)
    }
  }, [deleteTargetId, ownSelectedId, t])

  const deleteTargetMessage =
    deleteTargetId !== null
      ? (messages.find((m) => m.id === deleteTargetId) ?? null)
      : null

  const header = (
    <div className="flex items-center justify-between gap-3 pb-4">
      <div>
        <h2 className="text-base font-semibold">{t("title")}</h2>
        <p className="text-xs text-muted-foreground mt-1">{t("description")}</p>
      </div>
    </div>
  )

  const error = loadError ? (
    <div className="mb-3 rounded-md border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-400">
      {loadError}
    </div>
  ) : null

  const editor = selectedMessage ? (
    <div className="h-full flex flex-col">
      <div className="flex-1 overflow-y-auto p-4 space-y-4">
        <div className="space-y-1.5">
          <Label htmlFor="quick-message-title" className="text-xs">
            {t("fields.title")}
          </Label>
          <Input
            id="quick-message-title"
            ref={titleInputRef}
            value={draftTitle}
            onChange={(event) => setDraftTitle(event.target.value)}
            placeholder={t("fields.titlePlaceholder")}
          />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="quick-message-content" className="text-xs">
            {t("fields.content")}
          </Label>
          <Textarea
            id="quick-message-content"
            value={draftContent}
            onChange={(event) => setDraftContent(event.target.value)}
            placeholder={t("fields.contentPlaceholder")}
            className="min-h-[16.25rem]"
          />
        </div>
      </div>
      <div className="border-t px-4 py-3 flex items-center justify-between gap-2">
        <Button
          size="sm"
          variant="outline"
          onClick={() => setDeleteTargetId(selectedMessage.id)}
          className="text-red-500 hover:text-red-500"
        >
          <Trash2 className="h-3.5 w-3.5" />
          {t("actions.delete")}
        </Button>
        <Button
          size="sm"
          onClick={() => {
            handleSave().catch((err) => {
              console.error("[QuickMessagesSettings] save failed:", err)
            })
          }}
          disabled={saving || !isDirty}
        >
          {saving ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <Save className="h-3.5 w-3.5" />
          )}
          {t("actions.save")}
        </Button>
      </div>
    </div>
  ) : null

  const dialogs = (
    <AlertDialog
      open={deleteTargetId !== null}
      onOpenChange={(open) => {
        if (!open) setDeleteTargetId(null)
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("confirmDelete.title")}</AlertDialogTitle>
          <AlertDialogDescription>
            {t("confirmDelete.message", {
              name: deleteTargetMessage?.title || t("untitled"),
            })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={deleting}>
            {t("confirmDelete.cancel")}
          </AlertDialogCancel>
          <AlertDialogAction
            onClick={(event) => {
              event.preventDefault()
              handleDelete().catch((err) => {
                console.error("[QuickMessagesSettings] delete failed:", err)
              })
            }}
            disabled={deleting}
          >
            {deleting ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
            {t("confirmDelete.confirm")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )

  return (
    <QuickMessagesLayout
      render={renderLayout}
      parts={{
        loading,
        header,
        error,
        messages,
        filtered: filteredMessages,
        search: { query: searchQuery, setQuery: setSearchQuery },
        selectedId,
        selected: selectedMessage,
        select,
        create,
        creating,
        reorder: {
          preview: handleReorder,
          commit: commitReorder,
          busy: reordering,
        },
        editor,
        dialogs,
      }}
    />
  )
}
