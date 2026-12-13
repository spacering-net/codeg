"use client"

import { useEffect, useRef } from "react"
import type { PromptInputBlock } from "@/lib/types"
import { supportsContextCompaction } from "@/lib/context-compaction"
import {
  AUTO_COMPACT_MIN_TRIGGER_TOKENS,
  IDLE_COMPACTION_COOLDOWN_MS,
  IDLE_COMPACTION_IDLE_MS,
  IDLE_COMPACTION_MIN_USED_TOKENS,
} from "@/lib/constants"

export interface UseIdleCompactionOptions {
  /** The connection's status; only a resting `connected` may compact. */
  status: string | null
  /** A send is already in flight. */
  admitting: boolean
  /** Viewers do not own the agent and must not prompt it. */
  isViewer: boolean
  /** Context-window tokens the session last reported. */
  usedTokens: number
  /** The session's context-window size, when the agent reports one. */
  contextMaxTokens?: number | null
  /** Compact once this share of the window is used (per-conversation setting). */
  thresholdPercent: number
  /** The agent's advertised slash commands, when known. */
  commands: readonly { name: string }[] | null
  /** Claude Code's `/compact` is standard even when not advertised. */
  agentType: string
  /** The persisted conversation row; `null` for a draft with nothing to compact. */
  conversationId: number | null
  /** The conversation's folder. The backend refuses a `conversation_id`
   * without its `folder_id`, so the send must carry both. */
  folderId: number | null
  /** Background shells/sub-agents/Remote Control/delegation outlive the turn. */
  hasLiveBackgroundWork: boolean
  sendPrompt: (
    blocks: PromptInputBlock[],
    opts: { conversationId: number; folderId: number | null }
  ) => Promise<boolean>
}

/**
 * Codeg-side idle compaction.
 *
 * Claude Code's own idle compaction does not run for the SDK `sdk-ts`
 * entrypoint codeg drives, so a long interactive session grows to the full
 * context window and re-sends it every turn. T3 compacts; this sends the
 * agent's `/compact` once the session has rested for a while above the
 * conversation's configured share of its window, then backs off for a
 * cooldown.
 *
 * It never runs during a turn, while a send is admitting, for a viewer, or
 * while background work still needs the context.
 */
export function useIdleCompaction({
  status,
  admitting,
  isViewer,
  usedTokens,
  contextMaxTokens = null,
  thresholdPercent,
  commands,
  agentType,
  conversationId,
  folderId,
  hasLiveBackgroundWork,
  sendPrompt,
}: UseIdleCompactionOptions): void {
  const lastCompactionAtRef = useRef(0)

  useEffect(() => {
    if (status !== "connected" || admitting || isViewer) return
    // A send needs the row it links and the folder that owns it; a draft that
    // never persisted has neither, and `send_prompt` refuses half a pair.
    if (conversationId == null || folderId == null) return
    if (hasLiveBackgroundWork) return
    // A ratio of the window the session reports, so a 1M agent is not
    // compacted at 8 % the way a 200k one is at 40 %. The absolute fallback
    // covers a session that has not reported a size yet.
    const triggerTokens =
      contextMaxTokens != null && contextMaxTokens > 0
        ? Math.max(
            AUTO_COMPACT_MIN_TRIGGER_TOKENS,
            Math.round((contextMaxTokens * thresholdPercent) / 100)
          )
        : IDLE_COMPACTION_MIN_USED_TOKENS
    if (usedTokens < triggerTokens) return
    if (!supportsContextCompaction(agentType, commands)) return
    if (
      Date.now() - lastCompactionAtRef.current <
      IDLE_COMPACTION_COOLDOWN_MS
    ) {
      return
    }

    const timer = window.setTimeout(() => {
      lastCompactionAtRef.current = Date.now()
      void sendPrompt([{ type: "text", text: "/compact" }], {
        conversationId,
        folderId,
      }).catch((e: unknown) => console.error("[useIdleCompaction] compact:", e))
    }, IDLE_COMPACTION_IDLE_MS)
    return () => window.clearTimeout(timer)
  }, [
    admitting,
    agentType,
    commands,
    contextMaxTokens,
    conversationId,
    folderId,
    hasLiveBackgroundWork,
    isViewer,
    sendPrompt,
    status,
    thresholdPercent,
    usedTokens,
  ])
}
