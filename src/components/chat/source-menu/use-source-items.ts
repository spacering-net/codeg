"use client"

import { useEffect, useMemo } from "react"
import { useTranslations } from "next-intl"

import { useAgentReadiness } from "@/components/settings/agents/page/use-agent-readiness"
import {
  itemsOf,
  type SourceItem,
} from "@/components/settings/agents/sources/source-view"
import type { KindSources } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import { sourceLabel } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { useNow } from "@/lib/usage-limits/use-now"
import { useSources } from "@/stores/sources-store"
import { useUsageLimitsStore } from "@/stores/usage-limits-store"

/** An agent's sources with how each stands. What is left of each is read
 *  while this is mounted: mount it with the list it is shown in. */
export function useSourceItems(kind: AgentType): {
  current: KindSources | null
  items: SourceItem[]
  now: number
} {
  const t = useTranslations("Sources.label")
  const { current } = useSources(kind)
  const { snapshots } = useAgentReadiness()
  const watch = useUsageLimitsStore((state) => state.watch)
  useEffect(() => watch(), [watch])
  const usage = useUsageLimitsStore((state) => state.snapshot)
  const now = useNow(60_000)
  const items = useMemo(() => {
    if (!current) return []
    const agent = getAgentLabel(kind)
    return itemsOf(current, {
      snapshots,
      usage,
      now,
      label: (source) => sourceLabel(source, agent, t),
    })
  }, [current, kind, snapshots, usage, now, t])
  return { current, items, now }
}
