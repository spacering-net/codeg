import {
  DEFAULT_SOURCE_POLICY,
  type AgentInstanceId,
  type KindSources,
  type ReadinessSnapshot,
  type SourceSummary,
} from "@/lib/agent-contract"
import type { UsageLimitsSnapshot, UsageWindow } from "@/lib/types"

/** A login that is used automatically, unless `more` says otherwise. */
export function source(
  id: AgentInstanceId,
  more: Partial<SourceSummary> = {}
): SourceSummary {
  return {
    id,
    source_type: "login",
    enabled: true,
    auto_use: true,
    account_mode: "separate_folder",
    ...more,
  }
}

/** Claude Code with `sources`; a new conversation starts on the first. */
export function claude(
  sources: SourceSummary[],
  more: Partial<KindSources> = {}
): KindSources {
  const first = sources[0]
  return {
    kind: "claude_code",
    policy: DEFAULT_SOURCE_POLICY,
    sources,
    next: first
      ? {
          type: "picked",
          instance: first.id,
          reason:
            sources.length > 1
              ? { type: "rule", rule: "in_order" }
              : { type: "only" },
        }
      : { type: "no_source", why: { type: "not_set_up" } },
    add: {
      login: true,
      account_modes: ["separate_folder", "share_history"],
      protocols: ["anthropic_messages"],
    },
    ...more,
  }
}

export function ready(
  id: AgentInstanceId,
  more: Partial<ReadinessSnapshot> = {}
): ReadinessSnapshot {
  return {
    instance: id,
    launch: { type: "ready" },
    auth: "signed_in",
    install: { type: "idle" },
    ...more,
  }
}

/** The five-hour window with `used` percent gone. */
export function fiveHours(
  used: number,
  resetsAt: string | null = null
): UsageWindow {
  return {
    id: "five_hour",
    kind: "session",
    label: "5 hours",
    scope_label: null,
    used_percent: used,
    resets_at: resetsAt,
    duration_mins: 300,
    model_scope: [],
  }
}

/** What was read of each source's limits. */
export function usage(
  windows: Record<AgentInstanceId, UsageWindow[]>
): UsageLimitsSnapshot {
  return {
    generation: "g",
    revision: 1,
    settings: {
      enabled: true,
      interval_mins: 10,
      disabled_agents: [],
      status_bar: true,
    },
    reports: Object.entries(windows).map(([id, own]) => ({
      id: `report:${id}`,
      source: "claude",
      provider_name: null,
      account_label: null,
      plan_label: null,
      agents: ["claude_code"],
      sources: [id],
      state: {
        kind: "available",
        windows: own,
        balances: [],
        reset_credits: null,
      },
      checked_at: null,
      succeeded_at: null,
      live_at: null,
      refresh: "auto",
      retry_at: null,
      next_read_at: null,
      fetching: false,
      rejections: [],
    })),
    agents: [],
  }
}
