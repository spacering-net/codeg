"use client"

/**
 * What one collab sub-agent op (`collabAgentToolCall`, see `@/lib/collab-tool`)
 * says about itself — its label, the child it names, the task it handed over
 * and the child session it can open — derived once for both places that draw
 * it: the timeline's collab row and the "N running" list above the composer.
 */

import { useMemo, useState } from "react"
import { useTranslations } from "next-intl"

import type { AdaptedToolCallPart } from "@/lib/adapters/ai-elements-adapter"
import {
  classifyCollabOp,
  isCodexThreadId,
  parseCollabToolInput,
  shortAgentId,
} from "@/lib/collab-tool"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import { useSessionViewerHost } from "./session-viewer-host-context"
import { childAccountOf, useTurnAgent } from "./turn-agent-context"

/**
 * The agent whose session store holds a collab child's thread, or null when
 * codeg cannot read it.
 *
 * Only codex: a child's thread id IS its rollout there. TRAE CLI, a codex fork,
 * sends the same collab ops, but its rollouts are a format of its own that
 * codeg does not parse (`acp/trae.rs`), so a link would only open an error. A
 * transcript drawn without its agent is codex's, whose wire this shape is.
 */
export function collabChildSessionAgent(
  agentType: AgentType | null
): AgentType | null {
  return agentType === null || agentType === "codex" ? "codex" : null
}

export function useCollabAgentCall(part: AdaptedToolCallPart) {
  const t = useTranslations("Folder.chat.collabAgent")
  const info = useMemo(() => parseCollabToolInput(part.input), [part.input])
  const agents = useMemo(() => info?.agents ?? [], [info])
  const op = classifyCollabOp(info?.op ?? null)
  const prompt = info?.prompt?.trim() || null
  const promptLine = prompt?.replace(/\s+/g, " ") ?? null
  const isRunning =
    part.state === "input-streaming" || part.state === "input-available"

  const label = (() => {
    switch (op) {
      case "spawn":
        return t("opSpawn")
      case "wait":
        return t("opWait")
      case "close":
        return t("opClose")
      case "resume":
        return t("opResume")
      case "list":
        return t("opList")
      default:
        return t("title")
    }
  })()
  const idBadge =
    agents.length === 0
      ? null
      : agents.length > 1
        ? `${shortAgentId(agents[0]!.threadId)} +${agents.length - 1}`
        : shortAgentId(agents[0]!.threadId)
  /** The op in one line: label, child id, task. */
  const title = [label, idBadge ? `#${idBadge}` : null, promptLine]
    .filter(Boolean)
    .join(" ")

  // One child only: with several, one link would pick one and drop the rest.
  // `isCodexThreadId` leaves out `list_agents`' name-keyed roster.
  const thread = useTurnAgent()
  const childAgent = collabChildSessionAgent(thread.agentType)
  const childId =
    childAgent && agents.length === 1 && isCodexThreadId(agents[0]!.threadId)
      ? agents[0]!.threadId
      : null
  const viewerHost = useSessionViewerHost()
  const [sessionOpen, setSessionOpen] = useState(false)
  const [sessionInstance, setSessionInstance] = useState<AgentInstanceId>()
  const openChildSession =
    childId && childAgent
      ? () => {
          const instance = childAccountOf(thread, part.toolCallId, childAgent)
          if (viewerHost) {
            viewerHost.open({
              kind: "agentSession",
              sessionId: childId,
              agentType: childAgent,
              instance,
              subagentType: null,
              description: null,
              // Keep re-reading the child's transcript until the op settles.
              live: isRunning,
            })
            return
          }
          setSessionInstance(instance)
          setSessionOpen(true)
        }
      : null

  return {
    info,
    agents,
    op,
    prompt,
    promptLine,
    isRunning,
    label,
    idBadge,
    title,
    childId,
    childAgent,
    viewerHost,
    sessionOpen,
    setSessionOpen,
    sessionInstance,
    openChildSession,
  }
}
