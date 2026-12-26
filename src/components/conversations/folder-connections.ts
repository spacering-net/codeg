// Which connections (an agent's sources) a folder is limited to: worked out
// from the sources listed and the limits stored with the folder.

import {
  canPick,
  listedAs,
  sourceOptions,
  type SourceChoice,
} from "@/components/agents/source-picker"
import type {
  AgentInstanceId,
  KindSources,
  SourceSummary,
} from "@/lib/agent-contract"
import type { AgentType, FolderDetail } from "@/lib/types"

export type SourceLimits = NonNullable<FolderDetail["source_limits"]>

/** One agent as the dialog shows it. */
export interface LimitedAgent {
  kind: AgentType
  /** The sources to tick: the ones turned on, and any ticked before. */
  options: SourceChoice[]
  /** The ones ticked; `null`: the folder uses any. */
  allowed: AgentInstanceId[] | null
}

/** Some agent has two sources or more turned on. */
export function hasSourceChoice(kinds: readonly KindSources[] | null): boolean {
  return (kinds ?? []).some(
    ({ sources }) => sources.filter((source) => source.enabled).length >= 2
  )
}

/**
 * The agents a folder can be limited for: those with something to choose
 * between, and those with a limit, so it can be lifted again. `label` names a
 * source of a kind.
 */
export function limitedAgents(
  kinds: readonly KindSources[],
  limits: SourceLimits,
  label: (kind: AgentType, source: SourceSummary) => string
): LimitedAgent[] {
  return kinds.flatMap((of) => {
    const stored = limits[of.kind] ?? []
    const allowed = [...new Set(stored.map((id) => listedAs(of, id)))]
    const options = sourceOptions(of, allowed, (source) =>
      label(of.kind, source)
    )
    if (allowed.length === 0 && options.length < 2) return []
    return [
      { kind: of.kind, options, allowed: allowed.length > 0 ? allowed : null },
    ]
  })
}

/** Every source that can be used now: what a new limit starts on. */
export function allOf({ options }: LimitedAgent): AgentInstanceId[] {
  return options.filter(canPick).map((option) => option.id)
}

/** The ticked ones after ticking or unticking `id`, in the order listed. */
export function withTick(
  { options, allowed }: LimitedAgent,
  id: AgentInstanceId,
  ticked: boolean
): AgentInstanceId[] {
  return options
    .map((option) => option.id)
    .filter((other) =>
      other === id ? ticked : (allowed ?? []).includes(other)
    )
}

/** `limits` with `kind` limited to `ids`; none lifts it. */
export function withLimit(
  limits: SourceLimits,
  kind: AgentType,
  ids: AgentInstanceId[]
): SourceLimits {
  const next = { ...limits }
  if (ids.length > 0) next[kind] = ids
  else delete next[kind]
  return next
}
