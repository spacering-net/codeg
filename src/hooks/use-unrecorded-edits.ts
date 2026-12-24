"use client"

import { useEffect, useRef } from "react"

import { getFolderConversation } from "@/lib/api"
import {
  forgetSentEdit,
  sentEditsOf,
  takeSentEdit,
  transcriptHoldsEdit,
  type SentEdit,
} from "@/lib/sent-edits"
import { getRuntimeSession } from "@/stores/conversation-runtime-store"

/** How long after its send an edited message may still be missing from the
 *  transcript only because the agent has not written it yet. */
export const EDIT_RECORD_GRACE_MS = 10_000
const READ_INTERVAL_MS = 2_500
/** Reads that fail say nothing either way; the next opening tries again. */
const MAX_READS = 12
/** Enough to reach back past the edited message to the one before it. */
const TAIL_TURNS = 200

/** The agent answered the message in this tab, so it has it. */
function answeredHere(runtimeId: number, editId: string): boolean {
  const turns = getRuntimeSession(runtimeId)?.localTurns ?? []
  const at = turns.findIndex((turn) => turn.id === editId)
  return at !== -1 && turns[at + 1]?.role === "assistant"
}

/**
 * Settle the edited messages sent in this conversation (`@/lib/sent-edits`):
 * once no turn runs, each is looked up in the transcript, and one the agent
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

    const check = async (): Promise<void> => {
      const edits = sentEditsOf(conversationId).filter((edit) => {
        if (!answeredHere(runtimeId, edit.id)) return true
        forgetSentEdit(edit.id)
        return false
      })
      if (edits.length === 0) return
      reads += 1
      const readAt = Date.now()
      const turns = await getFolderConversation(conversationId, {
        tailTurns: TAIL_TURNS,
      }).then(
        (detail) => detail.turns,
        () => null
      )
      if (cancelled) return
      let waiting = false
      for (const edit of edits) {
        const age = readAt - edit.sentAt
        if (turns && transcriptHoldsEdit(turns, edit)) {
          forgetSentEdit(edit.id)
        } else if (turns && (age < 0 || age >= EDIT_RECORD_GRACE_MS)) {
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
    void check()

    return () => {
      cancelled = true
      if (timer) clearTimeout(timer)
    }
  }, [conversationId, runtimeId, settled])
}
