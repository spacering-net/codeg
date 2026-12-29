"use client"

import { useMemo, type ReactNode } from "react"

import { useModelLabels } from "@/hooks/use-model-labels"
import type { AgentType } from "@/lib/types"
import {
  KnownInvocationsProvider,
  useKnownInvocations,
} from "./known-invocations-context"
import { ModelLabelProvider, useModelLabel } from "./model-label-context"
import { TurnAgentProvider, useTurnAgent } from "./turn-agent-context"
import { useTranscriptKnownInvocations } from "./use-transcript-known-invocations"

/**
 * A row of the thread, drawn as `agentType`'s: the names of its models, its
 * commands and skills, its sub-agents' sessions, its limits. That is the
 * thread's own agent but for what another one wrote before the conversation
 * went on with this one, which has no connection: its commands are the ones it
 * last advertised in the folder.
 *
 * The providers are there either way: a conversation that goes on with another
 * agent doesn't mount the rows already on screen anew.
 */
export function RowAgent({
  agentType,
  workspacePath,
  children,
}: {
  agentType: AgentType
  workspacePath: string | null
  children: ReactNode
}) {
  const thread = useTurnAgent()
  const threadLabel = useModelLabel()
  const threadInvocations = useKnownInvocations()
  const earlier = agentType === thread.agentType ? null : agentType
  const earlierLabel = useModelLabels(earlier)
  const earlierInvocations = useTranscriptKnownInvocations(
    earlier,
    null,
    workspacePath
  )
  const row = useMemo(
    () => (earlier ? { ...thread, agentType: earlier } : thread),
    [thread, earlier]
  )
  return (
    <TurnAgentProvider value={row}>
      <ModelLabelProvider value={earlier ? earlierLabel : threadLabel}>
        <KnownInvocationsProvider
          value={earlier ? earlierInvocations : threadInvocations}
        >
          {children}
        </KnownInvocationsProvider>
      </ModelLabelProvider>
    </TurnAgentProvider>
  )
}
