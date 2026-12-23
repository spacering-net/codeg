import { useCallback } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useTaskContext } from "@/contexts/task-context"
import { getFolderConversation } from "@/lib/api"
import {
  exportAsHtml,
  exportAsImage,
  exportAsMarkdown,
  ExportTooLongError,
} from "@/lib/export-conversation"
import { isWindowedDetail } from "@/lib/turn-window"
import type { DbConversationDetail } from "@/lib/types"
import { useExportLabels } from "@/lib/use-export-labels"
import {
  getRuntimeSession,
  wholeTranscriptTurns,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"

/** Whether a conversation has a transcript to export: a loaded detail, or turns
 *  completed in this session (a draft-started tab never loads a detail). */
export function hasExportableTranscript(
  session: ConversationRuntimeSession | null | undefined
): boolean {
  return (
    session != null && (session.detail != null || session.localTurns.length > 0)
  )
}

/** Whether `detail` is a tail window, with older turns left out. */
function isPartialDetail(detail: DbConversationDetail): boolean {
  return isWindowedDetail(detail) && detail.turns_offset > 0
}

/**
 * Export a conversation — as Markdown, HTML or an image — from its loaded
 * transcript (the whole of it: a tail window is fetched in full first).
 * Each reports its outcome as a toast, the image also as a task. Shared by
 * the conversation panel's context menu and the phone's conversation menu.
 *
 * `runtimeConversationId` is the key the tab's session lives under when it is
 * not the row id: a tab that started as a draft keeps its virtual one.
 */
export function useConversationExport(
  conversationId: number | null,
  runtimeConversationId?: number | null
) {
  const t = useTranslations("Folder.conversation")
  const { addTask, updateTask } = useTaskContext()
  const exportLabels = useExportLabels()

  const getExportData = useCallback(async () => {
    if (!conversationId) return null
    const sessionId = runtimeConversationId ?? conversationId
    const session = getRuntimeSession(sessionId)
    if (!session || !hasExportableTranscript(session)) return null
    let detail = session.detail
    let turns = detail?.turns ?? []
    // The loaded detail may be a tail WINDOW (paginated loading), or lack the
    // turns completed since it was loaded, the agent's out-of-turn ones
    // included; an export must cover the whole transcript, so fetch the legacy
    // full response on demand. The window is full when it starts at offset 0.
    if (
      !detail ||
      session.localTurns.length > 0 ||
      session.backgroundTurns.length > 0 ||
      session.pendingOutOfTurnContent ||
      isPartialDetail(detail)
    ) {
      detail = await getFolderConversation(
        session.dbConversationId ?? conversationId
      )
      // Against the session as it is now: a turn may have completed meanwhile.
      const now = getRuntimeSession(sessionId) ?? session
      turns = wholeTranscriptTurns(detail, now)
      // A transcript that is gone (deleted, or under a session id the agent
      // replaced) reads as an empty one, not as an error. There were turns to
      // read, so what is loaded stands in when it is whole; an empty file is
      // never passed off as the conversation.
      if (turns.length === 0) {
        if (now.detail && !isPartialDetail(now.detail)) {
          detail = now.detail
          turns = wholeTranscriptTurns(detail, now)
        }
        if (turns.length === 0) throw new Error("The transcript is empty")
      }
    }
    return {
      summary: detail.summary,
      turns,
      sessionStats: detail.session_stats,
      labels: exportLabels,
    }
  }, [conversationId, runtimeConversationId, exportLabels])

  const exportMarkdown = useCallback(async () => {
    try {
      const data = await getExportData()
      if (!data) return
      const result = await exportAsMarkdown(data)
      if (result === "saved") toast.success(t("exportSuccess"))
      // "cancelled": user dismissed the Save dialog — stay silent,
      // matching the downloadImage / workspace-download conventions.
    } catch (err) {
      toast.error(t("exportFailed"))
      console.error("[ConversationDetailPanel] export markdown:", err)
    }
  }, [getExportData, t])

  const exportHtml = useCallback(async () => {
    try {
      const data = await getExportData()
      if (!data) return
      const result = await exportAsHtml(data)
      if (result === "saved") toast.success(t("exportSuccess"))
    } catch (err) {
      toast.error(t("exportFailed"))
      console.error("[ConversationDetailPanel] export html:", err)
    }
  }, [getExportData, t])

  const exportImage = useCallback(async () => {
    const taskId = `export-image-${Date.now()}`
    addTask(taskId, t("exportImage"))
    updateTask(taskId, { status: "running" })
    try {
      const data = await getExportData()
      if (!data) {
        updateTask(taskId, { status: "completed" })
        return
      }
      const result = await exportAsImage(data)
      updateTask(taskId, { status: "completed" })
      if (result === "saved") toast.success(t("exportSuccess"))
    } catch (err) {
      updateTask(taskId, { status: "failed" })
      if (err instanceof ExportTooLongError) {
        toast.error(t("exportImageTooLong"))
      } else {
        toast.error(t("exportFailed"))
      }
      console.error("[ConversationDetailPanel] export image:", err)
    }
  }, [getExportData, t, addTask, updateTask])

  return { exportMarkdown, exportHtml, exportImage }
}
