"use client"

/**
 * Under a last turn that Codeg's closing cut off, or that left background work
 * running which ended with it: what happened, and a way to go on. "Continue"
 * sends an ordinary user message, in the user's language, that names what was
 * lost and asks the agent to check what already took effect first. Nothing is
 * sent without that click, unless Codeg was told to go on by itself after a
 * restart (`after-restart-settings.tsx`), which then takes the mark first.
 *
 * The backend marks such a conversation (`cut_off_at`) where going on is the
 * person's to decide, and the next message to it, whoever sends it, takes the
 * mark away. Of two "Continue" at once only the first goes out.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { CirclePause } from "lucide-react"

import { Button } from "@/components/ui/button"
import { conversationOutcome } from "@/lib/conversation-outcome"
import { subscribe } from "@/lib/platform"
import {
  CONVERSATION_CHANGED_EVENT,
  type AgentType,
  type BackgroundWork,
  type ConnectionStatus,
  type ConversationChange,
  type DbConversationSummary,
  type PromptDraft,
} from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

const NOTHING_LOST: BackgroundWork[] = []

type CutOffRow = Pick<
  DbConversationSummary,
  "cut_off_at" | "status" | "turn_failed" | "background_work"
>

/** The conversation's row as it is now, if it is cut off. A row the workspace
 *  list doesn't carry (an ask's) is followed here, from where it was loaded. */
function useCutOffRow(
  conversationId: number | null,
  loadedRow: CutOffRow | null | undefined
): CutOffRow | null {
  const listed = useAppWorkspaceStore((s) =>
    conversationId === null
      ? undefined
      : s.conversations.find((row) => row.id === conversationId)
  )
  const [told, setTold] = useState<DbConversationSummary | null>(null)
  const follow = !listed && loadedRow?.cut_off_at != null
  useEffect(() => {
    if (!follow || conversationId === null) return
    let disposed = false
    let unlisten: (() => void) | undefined
    void subscribe<ConversationChange>(CONVERSATION_CHANGED_EVENT, (change) => {
      if (change.kind !== "upsert" || change.summary.id !== conversationId)
        return
      setTold(change.summary)
    }).then((dispose) => {
      if (disposed) dispose()
      else unlisten = dispose
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [conversationId, follow])
  const row = listed ?? (told?.id === conversationId ? told : loadedRow)
  return row?.cut_off_at != null ? row : null
}

/** The offer to go on: what it says, and what its button does. */
export interface ContinueCutOff {
  text: string
  onContinue: () => void
}

export interface ContinueCutOffOptions {
  /** The saved conversation; `null` for a draft. */
  conversationId: number | null
  /** Its row as the open conversation loaded it. */
  loadedRow: CutOffRow | null | undefined
  agentType: AgentType
  /** The agent's session it goes on in. */
  sessionId: string | null | undefined
  /** This surface's own connection. */
  conn: { status: ConnectionStatus | null; isViewer: boolean }
  /** The connection takes a message now. */
  ready: boolean
  /** The surface has a reason of its own not to offer it: queued messages
   *  about to go out, a history that didn't load, nothing to run it on. */
  held: boolean
  /** Connects, as going into the input does. */
  connect: () => void
  /** Sends as the input does, with `continuesCutOff`. */
  send: (draft: PromptDraft) => void
}

/**
 * The offer to go on, or `null` where there is none: no cut-off turn, a
 * conversation that runs, connects or is somebody else's, an agent that can't
 * go on in its session. Without a connection it connects first, and sends once
 * that is up; if it doesn't come up, the click is over.
 */
export function useContinueCutOff({
  conversationId,
  loadedRow,
  agentType,
  sessionId,
  conn,
  ready,
  held,
  connect,
  send,
}: ContinueCutOffOptions): ContinueCutOff | null {
  const t = useTranslations("Folder.chat.cutOffTurn")
  const row = useCutOffRow(conversationId, loadedRow)
  const lost = row?.background_work ?? NOTHING_LOST
  // The turn itself was cut off, unless it had ended, well or not, and only
  // what it left running was.
  const turnCutOff =
    lost.length === 0 ||
    (row !== null && conversationOutcome(row) === "interrupted")
  const draft = useMemo<PromptDraft>(() => {
    const tasks = lost.map(({ name }) => `- ${name}`).join("\n")
    const text = !turnCutOff
      ? t("messageTasks", { tasks })
      : tasks
        ? `${t("message")}\n\n${t("lostTasks", { tasks })}`
        : t("message")
    return { blocks: [{ type: "text", text }], displayText: text }
  }, [lost, t, turnCutOff])

  const offered =
    row !== null &&
    !held &&
    !conn.isViewer &&
    // It always starts a new session.
    agentType !== "cline" &&
    Boolean(sessionId)
  const down =
    conn.status === null ||
    conn.status === "disconnected" ||
    conn.status === "error"

  // Clicked without a connection: goes out once there is one.
  const waitingRef = useRef(false)
  useEffect(() => {
    if (down) waitingRef.current = false
  }, [down])
  useEffect(() => {
    if (!waitingRef.current || down || (offered && !ready)) return
    waitingRef.current = false
    if (offered) send(draft)
  }, [down, draft, offered, ready, send])

  const onContinue = useCallback(() => {
    if (ready) {
      send(draft)
      return
    }
    waitingRef.current = true
    connect()
  }, [connect, draft, ready, send])

  const shown = offered && (ready || down)
  const text = turnCutOff ? t("text") : t("textTasks", { count: lost.length })
  return useMemo(
    () => (shown ? { text, onContinue } : null),
    [onContinue, shown, text]
  )
}

export function CutOffTurn({ text, onContinue }: ContinueCutOff) {
  const t = useTranslations("Folder.chat.cutOffTurn")
  return (
    <div
      role="note"
      data-testid="cut-off-turn"
      className="mt-3 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"
    >
      <CirclePause className="size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0 wrap-break-word">{text}</span>
      <Button type="button" size="xs" variant="outline" onClick={onContinue}>
        {t("continue")}
      </Button>
    </div>
  )
}
