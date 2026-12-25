"use client"

/**
 * Per-agent defaults editor for delegation. Lives inside the
 * "Multi-Agent Collaboration" settings card under the "Agent defaults" tab,
 * and reads like the assistant editor's agent card: the agent picked at the
 * top, its options as rows of the same card below it.
 *
 * Isolation guarantees (critical — see the v2 plan):
 *   1. Options come from a LIVE probe (`describeAgentOptions`), not from the
 *      chat-side `selectorsCache`. What the user sees here is what codeg-mcp
 *      will actually receive when it spawns a subagent.
 *   2. Saving a value here does NOT call `acpSetConfigOption` or write to
 *      `selector-prefs-storage.ts` localStorage. The chat input's own
 *      selectors are untouched. Persistence happens through the parent's
 *      `setDelegationSettings` save action only.
 *   3. The 30s in-memory snapshot cache lives in module scope here; it does
 *      NOT bleed into the chat context.
 */

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import {
  AlertCircle,
  AlertTriangle,
  Bot,
  Loader2,
  RotateCw,
} from "lucide-react"

import {
  AgentInstanceRow,
  instanceOf,
  isDefaultInstance,
} from "@/components/agents/instance-picker"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  type AgentOptionsSnapshot,
  type AgentType,
  type DelegationAgentDefaults,
} from "@/lib/types"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { describeAgentOptions } from "@/lib/api"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { toErrorMessage } from "@/lib/app-error"
import {
  AgentSelect,
  findModelRow,
  OptionBlock,
  OverrideOptionRow,
  StatusLine,
  useOptionRows,
  type OptionRow,
} from "./agent-options-editor"
import { PanelNotice } from "./panel-notice"

// Probe debounce. Without this, stepping through agents or models would kick
// off a real probe for every step (the backend serializes them per
// agent_type, but every queued probe still spawns the CLI). 250ms is below
// the threshold of feeling laggy while comfortably absorbing a mid-click
// reconsideration.
const PROBE_DEBOUNCE_MS = 250

interface CachedSnapshot {
  snapshot: AgentOptionsSnapshot
  ts: number
}
const SNAPSHOT_TTL_MS = 30_000
const MAX_CACHED_SNAPSHOTS = 32
/** What a probe asks: the agent, the account it runs as (`null` for the
 *  default one, or an added account's id) and the model it is set to. */
interface ProbeTarget {
  agent: AgentType
  account: AgentInstanceId | null
  model: string | null
}

// Keyed by the whole target: accounts can offer different models, and an agent
// that derives one option's choices from another's value (opencode lists
// `effort` per model) answers differently per model, so a cached snapshot for
// one must not serve another.
const snapshotCache = new Map<string, CachedSnapshot>()

function rememberSnapshot(key: string, entry: CachedSnapshot): void {
  snapshotCache.delete(key)
  snapshotCache.set(key, entry)
  // Expired snapshots are never served, so they go first: otherwise one read
  // shortly before it expired would outrank a fresh one in recency order and
  // push it out.
  const now = Date.now()
  for (const [cachedKey, cached] of snapshotCache) {
    if (now - cached.ts > SNAPSHOT_TTL_MS) snapshotCache.delete(cachedKey)
  }
  if (snapshotCache.size > MAX_CACHED_SNAPSHOTS) {
    const oldest = snapshotCache.keys().next()
    if (!oldest.done) snapshotCache.delete(oldest.value)
  }
}

function snapshotKey({ agent, account, model }: ProbeTarget): string {
  return JSON.stringify([agent, account, model])
}

function readCache(target: ProbeTarget): AgentOptionsSnapshot | null {
  const key = snapshotKey(target)
  const entry = snapshotCache.get(key)
  if (!entry) return null
  if (Date.now() - entry.ts > SNAPSHOT_TTL_MS) {
    snapshotCache.delete(key)
    return null
  }
  rememberSnapshot(key, entry)
  return entry.snapshot
}

function writeCache(target: ProbeTarget, snapshot: AgentOptionsSnapshot): void {
  rememberSnapshot(snapshotKey(target), { snapshot, ts: Date.now() })
}

/** How many values an agent's defaults override, an account of its own
 *  counting as one. */
function overrideCount(
  agent: AgentType,
  defaults: DelegationAgentDefaults | undefined
): number {
  if (!defaults) return 0
  return (
    (isDefaultInstance(instanceOf(agent, defaults.agent_instance)) ? 0 : 1) +
    (defaults.mode_id ? 1 : 0) +
    Object.keys(defaults.config_values ?? {}).length
  )
}

export interface DelegationAgentDefaultsPanelProps {
  value: Partial<Record<AgentType, DelegationAgentDefaults>>
  onChange: (next: Partial<Record<AgentType, DelegationAgentDefaults>>) => void
  disabled?: boolean
  /** The form's multi-agent switch: while it is off nothing here can be
   *  edited, and the tab says so. `null` while it loads. */
  delegationEnabled?: boolean | null
  /** Show the General tab, where that switch is. */
  onShowGeneral?: () => void
}

export function DelegationAgentDefaultsPanel({
  value,
  onChange,
  disabled,
  delegationEnabled = null,
  onShowGeneral,
}: DelegationAgentDefaultsPanelProps) {
  const t = useTranslations("AcpAgentSettings.multiAgent")
  // Custom ACP agents are delegation targets too (codeg-mcp advertises them
  // in `delegate_to_agent`'s enum), so the registry's list — in the user's
  // agent order — is the list offered. A disabled agent is left out of the
  // enum, so it is not offered here either.
  const { agents } = useAcpAgents()
  // The agent picked here; until then the first one that can run.
  const [picked, setPicked] = useState<AgentType | null>(null)
  const selectedAgent =
    picked ?? agents.find((a) => a.enabled && a.available)?.agent_type ?? null
  // The latest snapshot and what it was probed FOR, in ONE state value. It
  // outlives a newer probe: the account's list of models does not depend on
  // the model picked, so its model row stays offered while the rest is probed
  // again for a newly picked model.
  const [loaded, setLoaded] = useState<
    (ProbeTarget & { snapshot: AgentOptionsSnapshot }) | null
  >(null)
  // The probe for the latest target asked for: running, or failed.
  const [probe, setProbe] = useState<
    (ProbeTarget & { loading: boolean; error: string | null }) | null
  >(null)
  const reqIdRef = useRef(0)

  const loadSnapshot = useCallback(
    async (target: ProbeTarget, force: boolean) => {
      const { agent, account, model } = target
      // Bump FIRST so a cache hit also invalidates a probe still in flight for
      // the previous target — otherwise that probe's late answer would
      // replace the snapshot just shown for the current one.
      const reqId = ++reqIdRef.current
      if (!force) {
        const cached = readCache(target)
        if (cached) {
          setLoaded({ ...target, snapshot: cached })
          setProbe({ ...target, loading: false, error: null })
          return
        }
      }
      setProbe({ ...target, loading: true, error: null })
      try {
        const values = model ? { model } : null
        const fresh = await (account
          ? describeAgentOptions(agent, null, values, account)
          : describeAgentOptions(agent, null, values))
        if (reqIdRef.current !== reqId) return
        writeCache(target, fresh)
        setLoaded({ ...target, snapshot: fresh })
        setProbe({ ...target, loading: false, error: null })
      } catch (err: unknown) {
        if (reqIdRef.current !== reqId) return
        setProbe({ ...target, loading: false, error: toErrorMessage(err) })
      }
    },
    []
  )

  // The model currently selected for this agent (its saved override). The
  // probe applies it so option lists an agent derives per model — opencode's
  // `effort` — answer for THAT model instead of the agent's own default.
  const probeModel = selectedAgent
    ? (value[selectedAgent]?.config_values?.model ?? null)
    : null
  // The account its subagents run as, where that is an added one.
  const savedAccount = selectedAgent
    ? instanceOf(selectedAgent, value[selectedAgent]?.agent_instance)
    : null
  const probeAccount =
    savedAccount && !isDefaultInstance(savedAccount) ? savedAccount : null

  useEffect(() => {
    if (!selectedAgent) return
    // Debounce so rapid agent picks / model changes (each would fire a real
    // probe — even with backend serialization, each one still spawns the
    // CLI) collapse into a single load. Cancelling on cleanup means the
    // *last* target the user lands on wins, not the first.
    const handle = window.setTimeout(() => {
      void loadSnapshot(
        { agent: selectedAgent, account: probeAccount, model: probeModel },
        false
      )
    }, PROBE_DEBOUNCE_MS)
    return () => window.clearTimeout(handle)
  }, [selectedAgent, probeAccount, probeModel, loadSnapshot])

  // Rows of the selected agent's latest snapshot, in its producer's
  // vocabulary — whichever model that snapshot was probed for.
  const agentLoaded =
    loaded && loaded.agent === selectedAgent && loaded.account === probeAccount
      ? loaded
      : null
  const rows = useOptionRows(
    agentLoaded?.agent ?? null,
    agentLoaded?.snapshot ?? null
  )
  const forSelection = <T extends ProbeTarget>(x: T | null): x is T =>
    x !== null &&
    x.agent === selectedAgent &&
    x.account === probeAccount &&
    x.model === probeModel
  const probing = forSelection(probe) && probe.loading
  const probeError = forSelection(probe) && !probe.loading ? probe.error : null
  // Only a snapshot probed for EXACTLY the current target is offered
  // whole. For the whole debounce window after a pick the selection is
  // already the new one while the snapshot is still the previous one's; a
  // value picked off its other rows would land in the new selection.
  const current =
    probeError === null && !probing && forSelection(agentLoaded) ? rows : null
  const modelRow = rows ? findModelRow(rows) : null
  // The probe asked for the selected model and the agent did not switch to
  // it, so the options shown are its OTHER model's. They stay editable — any
  // of them may be left on Default — but the user is told, right under the
  // model.
  const modelNotSwitched =
    current !== null &&
    (agentLoaded?.snapshot.unapplied_config_ids?.includes("model") ?? false)

  const updateAgentDefaults = useCallback(
    (agent: AgentType, next: DelegationAgentDefaults) => {
      const updated: Partial<Record<AgentType, DelegationAgentDefaults>> = {
        ...value,
      }
      // An entry naming an account stays without any option: one that names
      // the default account (the bare agent) too, which resets the account
      // saved — an option picked after it would keep that one otherwise.
      if (
        !next.agent_instance &&
        !next.mode_id &&
        Object.keys(next.config_values).length === 0
      ) {
        delete updated[agent]
      } else {
        updated[agent] = next
      }
      onChange(updated)
    },
    [value, onChange]
  )

  const saved = selectedAgent ? value[selectedAgent] : undefined
  const currentModeId = saved?.mode_id ?? null
  const currentConfigValues = saved?.config_values ?? {}
  // Absent stays out of the entry: a save without it keeps the account.
  const currentAccount = saved?.agent_instance
    ? { agent_instance: saved.agent_instance }
    : {}

  const setRowValue = (row: OptionRow, next: string | null) => {
    if (!selectedAgent) return
    if (row.kind === "mode") {
      updateAgentDefaults(selectedAgent, {
        ...currentAccount,
        mode_id: next ?? undefined,
        config_values: { ...currentConfigValues },
      })
      return
    }
    const nextConfig = { ...currentConfigValues }
    if (next === null) {
      delete nextConfig[row.id]
    } else {
      nextConfig[row.id] = next
    }
    updateAgentDefaults(selectedAgent, {
      ...currentAccount,
      mode_id: currentModeId ?? undefined,
      config_values: nextConfig,
    })
  }

  const setAccount = (next: AgentInstanceId) => {
    if (!selectedAgent) return
    updateAgentDefaults(selectedAgent, {
      agent_instance: next,
      mode_id: currentModeId ?? undefined,
      config_values: { ...currentConfigValues },
    })
  }

  const renderRow = (row: OptionRow) => (
    <OptionBlock key={row.id}>
      <OverrideOptionRow
        row={row}
        value={
          row.kind === "mode"
            ? currentModeId
            : (currentConfigValues[row.id] ?? null)
        }
        onChange={(next) => setRowValue(row, next)}
        disabled={disabled}
      />
    </OptionBlock>
  )

  const retry = (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className="bg-background"
      onClick={() => {
        if (!selectedAgent) return
        void loadSnapshot(
          { agent: selectedAgent, account: probeAccount, model: probeModel },
          true
        )
      }}
    >
      <RotateCw aria-hidden />
      {t("retry")}
    </Button>
  )

  // The agent's options, as rows of its card — or, while they cannot be
  // offered, the model row (still the agent's list of models) and the line
  // saying why the rest is not there.
  const options = (): React.ReactNode => {
    // Nothing until the agent list says which agent to start on.
    if (selectedAgent === null) return null
    if (probeError !== null || current === null) {
      return (
        <>
          {modelRow ? renderRow(modelRow) : null}
          <OptionBlock>
            {probeError !== null ? (
              <StatusLine
                tone="error"
                icon={<AlertCircle className="size-3.5" aria-hidden />}
                action={retry}
              >
                {t("probeFailed", { detail: probeError })}
              </StatusLine>
            ) : (
              <StatusLine
                tone="muted"
                icon={<Loader2 className="size-3.5 animate-spin" aria-hidden />}
              >
                {t("probing")}
              </StatusLine>
            )}
          </OptionBlock>
        </>
      )
    }
    if (current.length === 0) {
      return (
        <OptionBlock>
          <StatusLine tone="muted">{t("noConfigAvailable")}</StatusLine>
        </OptionBlock>
      )
    }
    const notSwitched = modelNotSwitched ? (
      <OptionBlock key="model-not-switched">
        <StatusLine
          tone="warning"
          icon={<AlertTriangle className="size-3.5" aria-hidden />}
          action={retry}
        >
          {t("modelNotSwitched")}
        </StatusLine>
      </OptionBlock>
    ) : null
    // The model row leads the options hanging off it (`buildOptionRows`);
    // the warning about it goes right under it, above the options it is about.
    const model = findModelRow(current)
    return (
      <>
        {model ? null : notSwitched}
        {current.flatMap((row) =>
          row === model ? [renderRow(row), notSwitched] : [renderRow(row)]
        )}
      </>
    )
  }

  return (
    <div className="space-y-3">
      <p className="text-xs leading-5 text-muted-foreground">
        {t("agentDefaultsDescription")}
      </p>

      {delegationEnabled === false ? (
        <PanelNotice
          tone="warning"
          icon={<AlertTriangle className="size-3.5" aria-hidden />}
          action={
            onShowGeneral ? (
              <Button
                size="xs"
                variant="outline"
                className="bg-background"
                onClick={onShowGeneral}
              >
                {t("assistants.delegationOffAction", {
                  tab: t("tabGeneral"),
                })}
              </Button>
            ) : null
          }
        >
          {t("agentDefaultsDelegationOff")}
        </PanelNotice>
      ) : null}

      <SettingCard>
        <SettingRow
          icon={Bot}
          title={t("assistants.agentLabel")}
          description={t("agentDefaultsAgentHint")}
          control={
            <AgentSelect
              value={selectedAgent}
              onChange={setPicked}
              agents={agents.filter(
                (a) => a.enabled || a.agent_type === selectedAgent
              )}
              // Which agents already carry overrides, without opening each.
              badge={(agent) => {
                const count = overrideCount(
                  agent.agent_type,
                  value[agent.agent_type]
                )
                return count > 0 ? t("overrideCount", { count }) : null
              }}
              disabled={disabled}
            />
          }
        />
        <AgentInstanceRow
          kind={selectedAgent}
          value={saved?.agent_instance}
          onChange={setAccount}
          disabled={disabled}
        />
        {options()}
      </SettingCard>
    </div>
  )
}
