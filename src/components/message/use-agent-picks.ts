"use client"

import { useCallback, useMemo, useSyncExternalStore } from "react"
import { useTranslations } from "next-intl"

import {
  knownOptionsFor,
  mentionRows,
  pickLabels,
} from "@/components/chat/composer/agent-mention-options"
import { picksOfQuery } from "@/components/chat/composer/reference-uri"
import { useOptionRows } from "@/components/settings/agent-options-editor"
import type { CollabAgent } from "@/lib/collab"
import {
  getKnownAgentOptions,
  subscribeKnownAgentOptions,
} from "@/lib/known-agent-options"
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"

/** What the user picked for an agent when mentioning it, as its badge read:
 *  `GPT-6.3 Astra`, `High`. A value this window has no name for stays as it
 *  is. */
export function useAgentPicks(
  agent: Pick<CollabAgent, "agent_type" | "options"> | null
): string[] {
  const tOptions = useTranslations("AcpAgentSettings.multiAgent")
  const on = tOptions("booleanOn")
  const off = tOptions("booleanOff")
  const query = agent?.options ?? null
  const picks = useMemo(() => picksOfQuery(query), [query])
  const agentType = agent && picks.length > 0 ? agent.agent_type : null

  const getKnown = useCallback(
    () => (agentType ? getKnownAgentOptions(agentType, null) : null),
    [agentType]
  )
  const known = useSyncExternalStore(
    subscribeKnownAgentOptions,
    getKnown,
    getKnown
  )
  const offered = useMemo(() => {
    if (!known) return null
    const model = picks.find(([id]) => id === MODEL_CONFIG_OPTION_ID)?.[1]
    return {
      modes: null,
      config_options: knownOptionsFor(known, model ?? null, true),
    }
  }, [known, picks])
  const rows = useOptionRows(agentType, offered)
  return useMemo(
    () => pickLabels(rows ? mentionRows(rows) : [], picks, { on, off }),
    [off, on, picks, rows]
  )
}
