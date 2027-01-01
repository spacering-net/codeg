import { useMemo } from "react"

import type { DelegationIdentity } from "@/hooks/use-delegation-card-model"
import type { CollabAgent } from "@/lib/collab"
import type { AgentType } from "@/lib/types"

/** Who an agent runs as, for the glyphs and names that draw it. `fallback`:
 *  the kind to show while the tree doesn't have the agent. */
export function useCollabIdentity(
  agent: Pick<CollabAgent, "agent_type" | "bot_uid"> | null,
  fallback: AgentType | null = null
): DelegationIdentity {
  const agentType = agent?.agent_type ?? fallback
  const botUid = agent?.bot_uid ?? null
  return useMemo(
    () => ({ agentType, assistantId: null, assistantName: null, botUid }),
    [agentType, botUid]
  )
}
