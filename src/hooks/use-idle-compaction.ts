"use client"

import { useEffect, useRef } from "react"
import type { PromptInputBlock } from "@/lib/types"
import {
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
  /** The agent's advertised slash commands, when known. */
  commands: readonly { name: string }[] | null
  /** Claude Code's `/compact` is standard even when not advertised. */
  agentType: string
  conversationId: number
  /** Background shells/sub-agents/Remote Control/delegation outlive the turn. */
  hasLiveBackgroundWork: boolean
  sendPrompt: (
    blocks: PromptInputBlock[],
    opts: { conversationId: number }
  ) => Promise<boolean>
}

/**
 * Codeg-side idle compaction.
 *
 * Claude Code's own idle compaction does not run for the SDK `sdk-ts`
 * entrypoint codeg drives, so a long interactive session grows to the full
 * context window and re-sends it every turn. T3 compacts; this sends the
 * agent's `/compact` once the session has rested for a while above a
 * conservative context budget, then backs off for a cooldown.
 *
 * It never runs during a turn, while a send is admitting, for a viewer, or
 * while background work still needs the context.
 */
export function useIdleCompaction({
  status,
  admitting,
  isViewer,
  usedTokens,
  commands,
  agentType,
  conversationId,
  hasLiveBackgroundWork,
  sendPrompt,
}: UseIdleCompactionOptions): void {
  const lastCompactionAtRef = useRef(0)

  useEffect(() => {
    if (status !== "connected" || admitting || isViewer) return
    if (hasLiveBackgroundWork) return
    if (usedTokens < IDLE_COMPACTION_MIN_USED_TOKENS) return
    const compact =
      agentType === "claude_code" ||
      (commands?.some(
        (command) => command.name.replace(/^\//, "").toLowerCase() === "compact"
      ) ??
        false)
    if (!compact) return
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
      }).catch((e: unknown) => console.error("[useIdleCompaction] compact:", e))
    }, IDLE_COMPACTION_IDLE_MS)
    return () => window.clearTimeout(timer)
  }, [
    admitting,
    agentType,
    commands,
    conversationId,
    hasLiveBackgroundWork,
    isViewer,
    sendPrompt,
    status,
    usedTokens,
  ])
}
