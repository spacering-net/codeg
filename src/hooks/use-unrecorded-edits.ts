"use client"

import { useEffect, useRef } from "react"

import { userTurnsOfTimeline } from "@/lib/adapters/timeline-turns"
import type { Item } from "@/lib/agent-contract"
import { getConversationTranscript } from "@/lib/api/history-transcript"
import {
  forgetSentEdit,
  historyHoldsEdit,
  sentEditsOf,
  takeSentEdit,
  type SentEdit,
} from "@/lib/sent-edits"
import type { MessageTurn } from "@/lib/types"
import { getRuntimeSession } from "@/stores/conversation-runtime-store"

/** How long after its send an edited message may still be missing from the
 *  transcript only because the agent has not written it yet. */
export const EDIT_RECORD_GRACE_MS = 10_000
const READ_INTERVAL_MS = 2_500
/** Reads that fail say nothing either way; the next opening tries again. */
const MAX_READS = 12
const REPLY: readonly Item["type"][] = [
  "assistant_text",
  "reasoning",
  "tool_call",
]

/** The agent answered the message, so it has it. The message alone proves
 *  nothing: the live transcript shows it from its send on. */
function answeredHere(runtimeId: number, editId: string): boolean {
  const items = getRuntimeSession(runtimeId)?.transcript?.items ?? []
  const at = items.findIndex(
    (item) => item.type === "user_message" && item.op_id === editId
  )
  if (at === -1) return false
  const next = items
    .slice(at + 1)
    .find((item) => item.type === "user_message" || REPLY.includes(item.type))
  return next !== undefined && next.type !== "user_message"
}

/** The newest user messages the agent's own history holds, oldest first. */
async function recordedPrompts(conversationId: number): Promise<MessageTurn[]> {
  const { items } = await getConversationTranscript(conversationId)
  return userTurnsOfTimeline([
    { key: "history", turn: null, items: items ?? [], live: false },
  ])
}

/**
 * Settle the edited messages sent in this conversation (`@/lib/sent-edits`):
 * once no turn runs, each is looked up in the agent's history, and one it
 * never wrote down is handed to `onUnrecorded`. Runs in the tab that sent the
 * edit and, if that was closed first, in the one that opens the conversation
 * next.
 */
export function useUnrecordedEdits({
  conversationId,
  runtimeId,
  settled,
  onUnrecorded,
}: {
  conversationId: number | null
  runtimeId: number
  /** Connected, with no turn running and no edit on its way out. */
  settled: boolean
  onUnrecorded: (edit: SentEdit) => void
}): void {
  const onUnrecordedRef = useRef(onUnrecorded)
  useEffect(() => {
    onUnrecordedRef.current = onUnrecorded
  }, [onUnrecorded])

  useEffect(() => {
    if (conversationId === null || !settled) return
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | null = null
    let reads = 0

    // The composer takes a text back in an animation frame, and a hidden page
    // has none: closed before it is shown again, the text would be in neither
    // place. So the edits are kept, and looked at once the page shows.
    const waitsForPage = (): boolean => {
      if (document.visibilityState !== "hidden") return false
      document.addEventListener("visibilitychange", look, { once: true })
      return true
    }

    const check = async (): Promise<void> => {
      if (waitsForPage()) return
      const edits = sentEditsOf(conversationId).filter((edit) => {
        if (!answeredHere(runtimeId, edit.id)) return true
        forgetSentEdit(edit.id)
        return false
      })
      if (edits.length === 0) return
      reads += 1
      const readAt = Date.now()
      const prompts = await recordedPrompts(conversationId).catch(() => null)
      if (cancelled || waitsForPage()) return
      let waiting = false
      for (const edit of edits) {
        const age = readAt - edit.sentAt
        if (prompts && historyHoldsEdit(prompts, edit)) {
          forgetSentEdit(edit.id)
        } else if (prompts && (age < 0 || age >= EDIT_RECORD_GRACE_MS)) {
          const taken = takeSentEdit(edit.id)
          if (taken) onUnrecordedRef.current(taken)
        } else {
          waiting = true
        }
      }
      if (waiting && reads < MAX_READS) {
        timer = setTimeout(() => void check(), READ_INTERVAL_MS)
      }
    }
    const look = () => void check()
    void check()

    return () => {
      cancelled = true
      document.removeEventListener("visibilitychange", look)
      if (timer) clearTimeout(timer)
    }
  }, [conversationId, runtimeId, settled])
}
