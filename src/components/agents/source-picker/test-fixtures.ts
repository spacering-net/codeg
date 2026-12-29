import {
  DEFAULT_SOURCE_POLICY,
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
  type SourceSummary,
} from "@/lib/agent-contract"

/** A source turned on: the kind's own settings for a bare kind, else a login
 *  called `name`. */
export function testSource(
  id: AgentInstanceId,
  name = "",
  more: Partial<SourceSummary> = {}
): SourceSummary {
  const own = parseAgentInstanceId(id)?.slug === null
  return {
    id,
    source_type: own ? "own" : "login",
    ...(name ? { name } : {}),
    enabled: true,
    auto_use: true,
    ...more,
  }
}

/** The kinds of these sources, each by the default rules. */
export function testKinds(...sources: SourceSummary[]): KindSources[] {
  const byKind = new Map<string, SourceSummary[]>()
  for (const source of sources) {
    const kind = parseAgentInstanceId(source.id)?.kind ?? source.id
    byKind.set(kind, [...(byKind.get(kind) ?? []), source])
  }
  return [...byKind].map(([kind, of]) => testSources(kind, of))
}

/** A kind with these sources, by the default rules. */
export function testSources(
  kind: string,
  sources: SourceSummary[],
  more: Partial<KindSources> = {}
): KindSources {
  const first = sources.find((source) => source.enabled && source.auto_use)
  return {
    kind,
    policy: DEFAULT_SOURCE_POLICY,
    sources,
    next: first
      ? {
          type: "picked",
          instance: first.id,
          reason: { type: "rule", rule: "in_order" },
        }
      : { type: "no_source", why: { type: "not_set_up" } },
    add: {},
    ...more,
  }
}
