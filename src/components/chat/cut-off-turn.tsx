"use client"

/**
 * Under a last turn that Codeg's closing cut off: what happened, and a way to
 * go on. "Continue" sends an ordinary user message, in the user's language,
 * that asks the agent to check what already took effect first. Nothing is
 * ever sent without that click.
 *
 * The backend marks such a conversation (`cut_off_at`) where going on is the
 * person's to decide, and the next message to it, whoever sends it, takes the
 * mark away. Of two "Continue" at once only the first goes out.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { CirclePause } from "lucide-react"

import { useAgentInstances } from "@/components/agents/instance-picker"
import { accountHoldOf } from "@/components/chat/composer/composer-account"
import { Button } from "@/components/ui/button"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { subscribe } from "@/lib/platform"
import {
  CONVERSATION_CHANGED_EVENT,
  type AgentType,
  type ConnectionStatus,
  type ConversationChange,
  type DbConversationSummary,
  type PromptDraft,
} from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/** The conversation's `cut_off_at` as its row has it now. A row the workspace
 *  list doesn't carry (an ask's) is followed here, from where it was loaded. */
function useCutOffMark(
  conversationId: number | null,
  loadedRow: Pick<DbConversationSummary, "cut_off_at"> | null | undefined
): string | null {
  const listed = useAppWorkspaceStore((s) =>
    conversationId === null
      ? undefined
      : s.conversations.find((row) => row.id === conversationId)
  )
  const [told, setTold] = useState<{ id: number; at: string | null } | null>(
    null
  )
  const follow = !listed && loadedRow?.cut_off_at != null
  useEffect(() => {
    if (!follow || conversationId === null) return
    let disposed = false
    let unlisten: (() => void) | undefined
    void subscribe<ConversationChange>(CONVERSATION_CHANGED_EVENT, (change) => {
      if (change.kind !== "upsert" || change.summary.id !== conversationId)
        return
      setTold({ id: conversationId, at: change.summary.cut_off_at ?? null })
    }).then((dispose) => {
      if (disposed) dispose()
      else unlisten = dispose
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [conversationId, follow])
  if (listed) return listed.cut_off_at ?? null
  if (told !== null && told.id === conversationId) return told.at
  return loadedRow?.cut_off_at ?? null
}

export interface ContinueCutOffOptions {
  /** The saved conversation; `null` for a draft. */
  conversationId: number | null
  /** Its row as the open conversation loaded it. */
  loadedRow: Pick<DbConversationSummary, "cut_off_at"> | null | undefined
  agentType: AgentType
  /** The account it runs on; `null` until its row is read. */
  account: AgentInstanceId | null
  /** The agent's session it goes on in. */
  sessionId: string | null | undefined
  /** This surface's own connection. */
  conn: { status: ConnectionStatus | null; isViewer: boolean }
  /** The connection takes a message now. */
  ready: boolean
  /** The surface has a reason of its own not to offer it: queued messages
   *  about to go out, a history that didn't load. */
  held: boolean
  /** Connects, as going into the input does. */
  connect: () => void
  /** Sends as the input does, with `continuesCutOff`. */
  send: (draft: PromptDraft) => void
}

/**
 * What "Continue" does, or `null` where it isn't offered: no cut-off turn, a
 * conversation that runs, connects or is somebody else's, an agent that can't
 * go on in its session, an account that is gone. Without a connection it
 * connects first, and sends once that is up; if it doesn't come up, the click
 * is over.
 */
export function useContinueCutOff({
  conversationId,
  loadedRow,
  agentType,
  account,
  sessionId,
  conn,
  ready,
  held,
  connect,
  send,
}: ContinueCutOffOptions): (() => void) | null {
  const t = useTranslations("Folder.chat.cutOffTurn")
  const mark = useCutOffMark(conversationId, loadedRow)
  const { instances } = useAgentInstances()
  const draft = useMemo<PromptDraft>(() => {
    const text = t("message")
    return { blocks: [{ type: "text", text }], displayText: text }
  }, [t])

  const offered =
    mark !== null &&
    !held &&
    !conn.isViewer &&
    // It always starts a new session.
    agentType !== "cline" &&
    Boolean(sessionId) &&
    account !== null &&
    accountHoldOf(agentType, account, instances) !== "removed"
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

  return offered && (ready || down) ? onContinue : null
}

export function CutOffTurn({ onContinue }: { onContinue: () => void }) {
  const t = useTranslations("Folder.chat.cutOffTurn")
  return (
    <div
      role="note"
      data-testid="cut-off-turn"
      className="mt-3 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"
    >
      <CirclePause className="size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0 wrap-break-word">{t("text")}</span>
      <Button type="button" size="xs" variant="outline" onClick={onContinue}>
        {t("continue")}
      </Button>
    </div>
  )
}
