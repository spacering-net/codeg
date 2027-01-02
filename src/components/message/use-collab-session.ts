import { useMemo } from "react"
import { useTranslations } from "next-intl"

import type { DelegationIdentity } from "@/hooks/use-delegation-card-model"
import { previewLine } from "@/lib/activity/format"
import type { CollabAgent } from "@/lib/collab"
import type { AgentType } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/** Most of a task that stands in for a title. */
const TASK_CHARS = 120

/**
 * Who a session runs as and what it is called, wherever one is named. `agent`
 * is the one in the tree. Of a session that isn't there, `given` is what the
 * call or the message says of it, and the workspace may have it in its list.
 * `title` is empty only when nothing is known, not even its number.
 */
export function useCollabSession(
  agent: CollabAgent | null,
  given: {
    sessionId?: number | null
    title?: string | null
    agentType?: AgentType | null
    task?: string | null
  } = {}
): { identity: DelegationIdentity; title: string } {
  const t = useTranslations("PersonalAgent.history")
  const id = agent?.conversation_id ?? given.sessionId ?? null
  const listed = useAppWorkspaceStore((state) =>
    agent || id === null
      ? undefined
      : state.conversations.find((row) => row.id === id)
  )
  const known = agent ?? listed
  const agentType = known?.agent_type ?? given.agentType ?? null
  const botUid = known?.bot_uid ?? null
  const identity = useMemo(
    () => ({ agentType, assistantId: null, assistantName: null, botUid }),
    [agentType, botUid]
  )
  const title =
    agent?.title ||
    given.title ||
    listed?.title ||
    previewLine(agent?.task ?? given.task, TASK_CHARS) ||
    (id === null ? "" : t("untitled", { id }))
  return { identity, title }
}
