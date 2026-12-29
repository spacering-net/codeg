import { useCallback } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useTaskContext } from "@/contexts/task-context"
import {
  createTimelineAdapter,
  type AdapterMessageText,
} from "@/lib/adapters/ai-elements-adapter"
import { legacyTurnOfMessage } from "@/lib/adapters/timeline-turns"
import { timelineViewsOf } from "@/lib/adapters/timeline-views"
import type { Item, OlderCursor } from "@/lib/agent-contract"
import { getFolderConversation } from "@/lib/api"
import { getReplyStats, type ReplyStats } from "@/lib/api/reply-stats"
import {
  getTranscriptItem,
  getTranscriptPage,
  getTranscriptSnapshot,
  isStaleTranscriptCursor,
} from "@/lib/api/transcript"
import { usePageHandoffName } from "@/lib/browser/use-page-handoff-name"
import {
  exportAsHtml,
  exportAsImage,
  exportAsMarkdown,
  ExportTooLongError,
} from "@/lib/export-conversation"
import type { MessageTurn } from "@/lib/types"
import { useExportLabels } from "@/lib/use-export-labels"
import {
  getRuntimeSession,
  prependPage,
  replaceItem,
  transcriptFromSnapshot,
  type ClientTranscript,
  type ConversationRuntimeSession,
} from "@/stores/conversation-runtime-store"
import {
  agentOf,
  hadSeveralAgents,
  sessionsOf,
} from "@/stores/conversation-runtime/transcript"

/** Whether a conversation has a transcript to export: a loaded detail, or a
 *  transcript with something in it (a draft-started tab never loads a
 *  detail). */
export function hasExportableTranscript(
  session: ConversationRuntimeSession | null | undefined
): boolean {
  return (
    session != null &&
    (session.detail != null || (session.transcript?.items.length ?? 0) > 0)
  )
}

/** How many trimmed items are read back at a time. */
const ITEM_READS_AT_ONCE = 4

function sameCursor(a: OlderCursor | null, b: OlderCursor | null): boolean {
  return a?.before === b?.before && a?.prefix_hash === b?.prefix_hash
}

/** Every trimmed item of `t` read back whole. Any read that fails, or finds
 *  the item gone, fails the whole: an export is never missing a payload. */
async function withAllPayloads(
  t: ClientTranscript,
  connectionId: string
): Promise<ClientTranscript> {
  const ids = [...t.trimmed]
  const items: Item[] = []
  let next = 0
  const worker = async () => {
    while (next < ids.length) {
      const id = ids[next]
      next += 1
      const item = await getTranscriptItem(connectionId, id)
      if (!item) throw new Error(`Transcript item ${id} is gone`)
      items.push(item)
    }
  }
  await Promise.all(
    Array.from({ length: Math.min(ITEM_READS_AT_ONCE, ids.length) }, worker)
  )
  return items.reduce(replaceItem, t)
}

/** The connection's transcript from a fresh snapshot, paged back to the
 *  first turn, its trimmed items read back. Nothing of it goes into the
 *  store: what the thread shows stays as it is. */
async function readWholeTranscript(
  connectionId: string
): Promise<ClientTranscript> {
  let t = transcriptFromSnapshot(
    await getTranscriptSnapshot(connectionId),
    connectionId
  )
  while (t.older) {
    const cursor = t.older
    t = prependPage(t, await getTranscriptPage(connectionId, cursor))
    if (t.older && sameCursor(t.older, cursor)) {
      throw new Error("A transcript page did not move back")
    }
  }
  return withAllPayloads(t, connectionId)
}

/** `readWholeTranscript`, started over once when a cursor went stale (the
 *  transcript moved between the snapshot and a page). */
async function readLiveTranscript(
  connectionId: string
): Promise<ClientTranscript> {
  try {
    return await readWholeTranscript(connectionId)
  } catch (err) {
    if (!isStaleTranscriptCursor(err)) throw err
    return readWholeTranscript(connectionId)
  }
}

/** `items`, a part of the conversation that is missing told of as `lost`. */
function sayingWhatIsLost(items: readonly Item[], lost: string): Item[] {
  return items.map((item) =>
    item.type === "notice" && item.code === "history_unreadable"
      ? { ...item, text: lost }
      : item
  )
}

/** `t` read back as turns, the way the thread renders it, each reply with what
 *  it cost and which models gave it. A running turn comes as far as it has
 *  got. */
function transcriptTurns(
  t: ClientTranscript,
  text: AdapterMessageText,
  replies: readonly ReplyStats[]
): MessageTurn[] {
  const adapter = createTimelineAdapter()
  const ctx = {
    text,
    trimmed: t.trimmed,
    replyStats: new Map(replies.map((reply) => [reply.item_id, reply])),
  }
  return timelineViewsOf(t.items, t.turns, false).flatMap((view) => {
    const turnId = view.turn?.turn_id ?? null
    return adapter.adapt(view, ctx).map((message) => ({
      ...legacyTurnOfMessage(message, turnId),
      usage: message.usage,
      duration_ms: message.duration_ms,
      model: message.models?.join(", ") ?? message.model,
    }))
  })
}

/**
 * Export a conversation — as Markdown, HTML or an image — whole, from one
 * source. A conversation a connection follows exports that connection's
 * transcript (a live connection's starts with the conversation's whole
 * history); any other, its saved record (a tail window is fetched in full
 * first). A read that fails fails the export: a part is never saved as the
 * whole. What the agent's files no longer have is told of in it. Each reports
 * its outcome as a toast, the image also as a task.
 * Shared by the conversation panel's context menu and the phone's
 * conversation menu.
 *
 * `runtimeConversationId` is the key the tab's session lives under when it is
 * not the row id: a tab that started as a draft keeps its virtual one.
 */
export function useConversationExport(
  conversationId: number | null,
  runtimeConversationId?: number | null
) {
  const t = useTranslations("Folder.conversation")
  const sharedT = useTranslations("Folder.chat.shared")
  const transcriptT = useTranslations("ChatTranscript")
  const pageHandoffName = usePageHandoffName()
  const { addTask, updateTask } = useTaskContext()
  const exportLabels = useExportLabels()

  const getExportData = useCallback(async () => {
    if (!conversationId) return null
    const sessionId = runtimeConversationId ?? conversationId
    const session = getRuntimeSession(sessionId)
    if (!session || !hasExportableTranscript(session)) return null
    const rowId = session.dbConversationId ?? conversationId
    const connectionId = session.transcript?.connectionId ?? null
    const lost = transcriptT("notice.history_unreadable")

    if (connectionId !== null) {
      const [transcript, replies] = await Promise.all([
        readLiveTranscript(connectionId),
        // Nothing of the conversation is missing without its numbers.
        getReplyStats(rowId, connectionId).catch(() => []),
      ])
      const turns = transcriptTurns(
        { ...transcript, items: sayingWhatIsLost(transcript.items, lost) },
        {
          attachedResources: sharedT("attachedResources"),
          toolCallFailed: sharedT("toolCallFailed"),
          pageHandoffName,
        },
        replies
      )
      if (turns.length === 0) throw new Error("The transcript is empty")
      // The row for its summary and stats; the turns are the transcript's.
      const readRow = () => getFolderConversation(rowId, { tailTurns: 1 })
      if (hadSeveralAgents(transcript.items)) {
        // What was loaded may be from before another agent took over.
        const row = await readRow()
        // The line a switch draws has nothing to say as a turn.
        const said = turns.filter(
          (turn) => turn.role !== "system" || turn.blocks.length > 0
        )
        const sessions = sessionsOf(transcript)
        return {
          summary: row.summary,
          turns: said,
          sessionStats: row.session_stats,
          turnAgents: said.map(
            (turn) => agentOf(sessions, turn.id) ?? row.summary.agent_type
          ),
          agentStats: row.agent_stats,
          labels: exportLabels,
        }
      }
      const row = session.detail ?? (await readRow())
      return {
        summary: row.summary,
        turns,
        sessionStats: row.session_stats,
        labels: exportLabels,
      }
    }

    // Not the loaded detail: that one leaves out what the agent said, and may
    // start in the middle.
    const detail = await getFolderConversation(rowId)
    // A transcript that is gone (deleted, or under a session id the agent
    // replaced) reads as an empty one, not as an error; an empty file is
    // never passed off as the conversation.
    if (detail.turns.length === 0) throw new Error("The transcript is empty")
    let { turns, turn_agents: turnAgents } = detail
    if (detail.incomplete) {
      // The record doesn't say where the part was.
      const missing: MessageTurn = {
        id: "missing",
        role: "system",
        blocks: [{ type: "text", text: lost }],
        timestamp: "",
      }
      turns = [missing, ...turns]
      if (turnAgents?.length) turnAgents = [turnAgents[0], ...turnAgents]
    }
    return {
      summary: detail.summary,
      turns,
      sessionStats: detail.session_stats,
      turnAgents,
      agentStats: detail.agent_stats,
      labels: exportLabels,
    }
  }, [
    conversationId,
    runtimeConversationId,
    exportLabels,
    sharedT,
    transcriptT,
    pageHandoffName,
  ])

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
