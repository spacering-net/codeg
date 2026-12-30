"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import { findSource } from "@/lib/source-label"
import { useSources } from "@/stores/sources-store"

/**
 * Names the agent a source is of, where a conversation has several: with which
 * of its sources, when it has more than one, and a `note` beside that.
 */
export function useAgentSourceName(): (
  id: AgentInstanceId,
  note?: string | null
) => string {
  const t = useTranslations("ChatTranscript.segmentBoundary")
  const { kinds } = useSources()
  const sourceName = useSourceName()
  return useCallback(
    (id, note = null) => {
      const kind = parseAgentInstanceId(id)?.kind
      const sources = kinds?.find((of) => of.kind === kind)?.sources ?? []
      const beside = [
        sources.length > 1 && findSource(kinds, id) ? sourceName(id) : null,
        note,
      ].filter((word) => word !== null)
      const agent = getAgentLabel(kind ?? id)
      return beside.length > 0
        ? t("named", { agent, source: beside.join(" · ") })
        : agent
    },
    [kinds, sourceName, t]
  )
}
