import { create } from "zustand"
import type { AdaptedContentPart } from "@/lib/adapters/ai-elements-adapter"
import { mcpResultPayload } from "@/lib/activity/mcp"
import {
  batchMessageIds,
  sessionMessageHeader,
  type SessionMessageAnchor,
} from "@/lib/session-message-text"

type Jump = { conversationId: number; anchor: SessionMessageAnchor }

export const useSessionMessageJump = create<{ pending: Jump | null }>(() => ({
  pending: null,
}))

export function findSessionMessageSource(
  groups: ReadonlyArray<{
    role: "user" | "assistant" | "system"
    parts: AdaptedContentPart[]
  } | null>,
  anchor: SessionMessageAnchor
): number {
  let repliedTo = false
  return groups.findIndex((group) => {
    if (!group) return false
    if (anchor.kind === "reply") {
      if (group.role === "assistant" && repliedTo) return true
      repliedTo =
        group.role === "user" &&
        group.parts.some(
          (part) =>
            part.type === "text" &&
            (sessionMessageHeader.exec(part.text)?.[2] === anchor.messageId ||
              batchMessageIds(part.text).includes(anchor.messageId))
        )
      return false
    }
    return group.parts.some((part) => {
      if (part.type !== "tool-call" || !part.output?.includes(anchor.messageId))
        return false
      const output = mcpResultPayload(part.output)?.json
      return (
        output != null &&
        typeof output === "object" &&
        "message_id" in output &&
        output.message_id === anchor.messageId
      )
    })
  })
}
