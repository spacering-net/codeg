"use client"

/**
 * An agent with EVERY option it advertises picked explicitly, nothing
 * preselected — the assistant editor's flow, shared with the other settings
 * that save such a selection (the commit message generator's agent).
 *
 * The options come from a live probe of the agent (`useAgentOptions`). Agents
 * that list one option's values per model (opencode's `effort`) make the order
 * matter: the model is picked first, the agent is re-probed FOR it, and only
 * when that snapshot has landed — and the probe confirms the agent really
 * switched (`unapplied_config_ids` without `model`) — are the other rows
 * offered. Picking them off any other snapshot would save values that do not
 * hold for the saved model.
 *
 * One level up the same holds for the model row itself: goose re-lists
 * `model` per `provider` (#1504). The rows its list hangs off
 * (`modelScopeRows`) are offered next to it from the start, and their picks
 * are probed with the model's.
 */

import { useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { AlertCircle, AlertTriangle, Loader2, RotateCw } from "lucide-react"

import {
  useAgentOptions,
  type AgentOptionsState,
} from "@/components/automations/use-agent-options"
import { Button } from "@/components/ui/button"
import { useAgentVocabulary } from "@/hooks/use-agent-vocabulary"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type {
  AgentOptionsSnapshot,
  AgentType,
  AssistantAgentConfig,
} from "@/lib/types"
import {
  buildOptionRows,
  findModelRow,
  modelScopeRows,
  OptionBlock,
  StatusLine,
  type OptionRow,
} from "./agent-options-editor"
import {
  effectivePick,
  type AssistantSelection,
} from "./assistant-agent-config"

/**
 * Where the options part of an editor stands. Everything but `ready` means
 * the selection cannot be completed (and so not saved) yet.
 *
 * `scopeRows` are the rows the model's list hangs off (`modelScopeRows`),
 * shown above it while the rest cannot be offered yet: picking one re-lists
 * the models (#1504).
 */
export type OptionsGate =
  | { kind: "no-agent" }
  /** The saved agent is disabled or not installed: show the saved names. */
  | { kind: "unavailable-agent" }
  | { kind: "loading"; scopeRows: OptionRow[]; modelRow: OptionRow | null }
  | {
      kind: "error"
      message: string
      scopeRows: OptionRow[]
      modelRow: OptionRow | null
    }
  /** The agent has a model selector and no model the agent offers is picked. */
  | { kind: "pick-model"; scopeRows: OptionRow[]; modelRow: OptionRow }
  /** A model is picked; waiting for the snapshot probed for it. */
  | { kind: "confirming"; scopeRows: OptionRow[]; modelRow: OptionRow }
  /** The probe for the picked model came back holding another model (or
   *  another value of a row the model list hangs off). */
  | { kind: "not-switched"; scopeRows: OptionRow[]; modelRow: OptionRow }
  | { kind: "ready"; rows: OptionRow[] }

/** The picks of `rows` the agent offers, keyed for comparison. */
function scopeKey(
  rows: readonly OptionRow[],
  values: Readonly<Record<string, string>> | null
): string {
  return JSON.stringify(
    rows
      .map((row) => [row.id, values?.[row.id] ?? null] as const)
      .filter(([, value]) => value !== null)
  )
}

/** A saved selection whose names stand in when the options cannot be read. */
export type SavedAgentSelection = Pick<
  AssistantAgentConfig,
  "agent_options" | "label_snapshot"
>

/**
 * Probe `agentType` — for the picked model, once there is one — and work out
 * which of its rows can be offered yet ({@link OptionsGate}).
 */
export function useRequiredOptionsGate({
  agentType,
  source,
  selection,
  unavailable,
}: {
  /** `null` while no agent is picked: nothing is probed. */
  agentType: AgentType | null
  /** The source fixed for the agent, whose models are offered; `null`: picked
   *  by its rules. */
  source: AgentInstanceId | null
  selection: AssistantSelection
  /** The saved agent cannot run here (disabled or not installed): it is not
   *  probed, and the saved names stand in for its options. */
  unavailable: boolean
}): { gate: OptionsGate; probe: AgentOptionsState } {
  const pickedModel = selection.configValues.model ?? null

  // The model row and the rows its list hangs off, as last read for this
  // agent on this source, with the picks of those rows that read was probed for. The models
  // an agent offers do not depend on the model picked, so while the agent is
  // re-probed for a newly picked model the row stays usable; they do depend
  // on the rows it hangs off, so a pick there drops it until the re-probe
  // lands. Those rows themselves stay up all along. `useAgentOptions` clears
  // its snapshot at the start of every probe, hence the copy. Another agent's
  // or source's options start from scratch.
  const [leadCache, setLeadCache] = useState<{
    agent: AgentType
    source: AgentInstanceId | null
    scopeRows: OptionRow[]
    scopeKey: string
    modelRow: OptionRow
  } | null>(null)
  const cachedLead =
    leadCache?.agent === agentType && leadCache.source === source
      ? leadCache
      : null
  // The ids probed with the model, known once the agent has been read, and
  // what the probe is sent for them: only values they offer, the same that
  // `selectionScopeKey` below counts.
  const scopeIds = useMemo(
    () => cachedLead?.scopeRows.map((row) => row.id) ?? [],
    [cachedLead]
  )
  const probeValues: Record<string, string> = Object.fromEntries(
    (cachedLead?.scopeRows ?? []).flatMap((row) => {
      const value = effectivePick(row, selection)
      return value === null ? [] : [[row.id, value]]
    })
  )
  if (pickedModel) probeValues.model = pickedModel
  const probe = useAgentOptions(
    agentType ?? "claude_code",
    null,
    agentType !== null && !unavailable,
    probeValues,
    scopeIds,
    source
  )
  const vocabulary = useAgentVocabulary(agentType)

  const agentSnapshot: AgentOptionsSnapshot | null =
    probe.snapshotAgentType === agentType && probe.snapshotSource === source
      ? probe.snapshot
      : null
  const agentSnapshotRows = useMemo(
    () => (agentSnapshot ? buildOptionRows(agentSnapshot, vocabulary) : null),
    [agentSnapshot, vocabulary]
  )
  const freshModelRow = agentSnapshotRows
    ? findModelRow(agentSnapshotRows)
    : null
  const freshLead = useMemo(() => {
    if (!agentSnapshotRows || !freshModelRow) return null
    const scopeRows = modelScopeRows(agentSnapshotRows)
    return {
      scopeRows,
      scopeKey: scopeKey(scopeRows, probe.snapshotConfig),
      modelRow: freshModelRow,
    }
  }, [agentSnapshotRows, freshModelRow, probe.snapshotConfig])
  useEffect(() => {
    // A copy kept across the probe's resets (see above), not derived state.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setLeadCache((prev) =>
      freshLead && agentType
        ? { agent: agentType, source, ...freshLead }
        : prev?.agent === agentType && prev.source === source
          ? prev
          : null
    )
  }, [freshLead, agentType, source])
  const lead = freshLead ?? cachedLead
  const scopeRows = useMemo(() => lead?.scopeRows ?? [], [lead])
  // What the rows the model hangs off are picked as now, counting only values
  // they offer — the probe is sent the same.
  const selectionScopeKey = scopeKey(
    scopeRows,
    Object.fromEntries(
      scopeRows.flatMap((row) => {
        const value = effectivePick(row, selection)
        return value === null ? [] : [[row.id, value]]
      })
    )
  )
  const modelRow =
    lead && lead.scopeKey === selectionScopeKey ? lead.modelRow : null

  // Rows of the snapshot probed for EXACTLY the current (agent, model, and
  // what the model hangs off). `current` alone does not say the last: the
  // ids sent along with the model are only learnt from the agent's answer.
  const current =
    probe.current &&
    (freshLead === null || freshLead.scopeKey === selectionScopeKey)
  const currentRows = current ? agentSnapshotRows : null
  const currentSnapshot = current ? agentSnapshot : null

  // A snapshot without `unapplied_config_ids` can only come from a backend
  // that predates the field — say one left in the 30s cache across a server
  // upgrade — so it confirms nothing. Probe again once, bypassing the cache;
  // the latch is keyed by what is probed and outlives the snapshot being
  // cleared by that very probe, so this never loops.
  const [reprobed, setReprobed] = useState<ReadonlySet<string>>(new Set())
  const confirmKey =
    agentType && pickedModel
      ? JSON.stringify([agentType, source, pickedModel, selectionScopeKey])
      : null
  const pickedModelOffered =
    modelRow !== null && effectivePick(modelRow, selection) !== null

  const gate: OptionsGate = useMemo(() => {
    if (agentType === null) return { kind: "no-agent" }
    if (unavailable) return { kind: "unavailable-agent" }
    if (probe.error && !probe.loading) {
      return { kind: "error", message: probe.error, scopeRows, modelRow }
    }
    if (currentRows && currentSnapshot) {
      const currentModelRow = findModelRow(currentRows)
      if (
        !currentModelRow ||
        (currentModelRow.kind === "select" && currentModelRow.empty)
      ) {
        return { kind: "ready", rows: currentRows }
      }
      const currentLead = {
        scopeRows: modelScopeRows(currentRows),
        modelRow: currentModelRow,
      }
      if (effectivePick(currentModelRow, selection) === null) {
        return { kind: "pick-model", ...currentLead }
      }
      const unapplied = currentSnapshot.unapplied_config_ids
      if (unapplied === undefined) {
        return confirmKey && reprobed.has(confirmKey)
          ? { kind: "not-switched", ...currentLead }
          : { kind: "confirming", ...currentLead }
      }
      if (
        unapplied.some(
          (id) =>
            id === "model" || currentLead.scopeRows.some((row) => row.id === id)
        )
      ) {
        return { kind: "not-switched", ...currentLead }
      }
      return { kind: "ready", rows: currentRows }
    }
    if (!modelRow) return { kind: "loading", scopeRows, modelRow: null }
    if (!pickedModelOffered) return { kind: "pick-model", scopeRows, modelRow }
    return { kind: "confirming", scopeRows, modelRow }
  }, [
    agentType,
    unavailable,
    probe.error,
    probe.loading,
    currentRows,
    currentSnapshot,
    scopeRows,
    modelRow,
    pickedModelOffered,
    selection,
    confirmKey,
    reprobed,
  ])

  // The forced re-probe for an unconfirmed snapshot (see `reprobed`).
  const needsReprobe =
    currentSnapshot !== null &&
    currentSnapshot.unapplied_config_ids === undefined &&
    pickedModelOffered &&
    confirmKey !== null &&
    !reprobed.has(confirmKey)
  const { reload } = probe
  useEffect(() => {
    if (!needsReprobe || !confirmKey) return
    // State, not a ref: the gate reads the latch while rendering.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setReprobed((prev) => new Set(prev).add(confirmKey))
    reload()
  }, [needsReprobe, confirmKey, reload])

  return { gate, probe }
}

/** The agent's options, as rows of the agent's card — or the line saying why
 *  they are not there yet. */
export function RequiredOptionsSection({
  gate,
  loading,
  saved,
  driftCount,
  renderRow,
  onRetry,
}: {
  gate: OptionsGate
  loading: boolean
  /** The saved selection while the agent and its options are untouched:
   *  whose names stand in when the options cannot be read. */
  saved: SavedAgentSelection | null
  driftCount: number
  renderRow: (row: OptionRow, disabled?: boolean) => React.ReactNode
  onRetry: () => void
}) {
  const t = useTranslations("AcpAgentSettings.multiAgent.assistants")
  const tm = useTranslations("AcpAgentSettings.multiAgent")
  const probing = (
    <OptionBlock>
      <StatusLine
        tone="muted"
        icon={<Loader2 className="size-3.5 animate-spin" aria-hidden />}
      >
        {tm("probing")}
      </StatusLine>
    </OptionBlock>
  )
  const retry = (disabled: boolean) => (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className="bg-background"
      onClick={onRetry}
      disabled={disabled}
    >
      <RotateCw aria-hidden />
      {tm("retry")}
    </Button>
  )
  switch (gate.kind) {
    case "no-agent":
      // The agent row says to pick one; there is nothing to show under it.
      return null
    case "unavailable-agent":
      return (
        <>
          <OptionBlock>
            <StatusLine
              tone="warning"
              icon={<AlertTriangle className="size-3.5" aria-hidden />}
            >
              {t("agentUnavailableHint")}
            </StatusLine>
          </OptionBlock>
          <SavedOptionLabels saved={saved} />
        </>
      )
    case "loading":
      return (
        <>
          {gate.scopeRows.map((row) => renderRow(row))}
          {probing}
        </>
      )
    case "error":
      return (
        <>
          {gate.scopeRows.map((row) => renderRow(row))}
          {gate.modelRow ? renderRow(gate.modelRow) : null}
          <OptionBlock>
            <StatusLine
              tone="error"
              icon={<AlertCircle className="size-3.5" aria-hidden />}
              action={retry(false)}
            >
              {tm("probeFailed", { detail: gate.message })}
            </StatusLine>
          </OptionBlock>
          <SavedOptionLabels saved={saved} />
        </>
      )
    case "pick-model":
      return (
        <>
          {gate.scopeRows.map((row) => renderRow(row))}
          {renderRow(gate.modelRow)}
          <OptionBlock>
            <StatusLine tone="muted">{t("pickModelFirst")}</StatusLine>
          </OptionBlock>
        </>
      )
    case "confirming":
      return (
        <>
          {gate.scopeRows.map((row) => renderRow(row))}
          {renderRow(gate.modelRow)}
          {probing}
        </>
      )
    case "not-switched":
      return (
        <>
          {gate.scopeRows.map((row) => renderRow(row))}
          {renderRow(gate.modelRow)}
          <OptionBlock>
            <StatusLine
              tone="warning"
              icon={<AlertTriangle className="size-3.5" aria-hidden />}
              action={retry(loading)}
            >
              {t("modelNotSwitched")}
            </StatusLine>
          </OptionBlock>
          <SavedOptionLabels saved={saved} />
        </>
      )
    case "ready":
      if (gate.rows.length === 0) {
        return (
          <OptionBlock>
            <StatusLine tone="muted">{tm("noConfigAvailable")}</StatusLine>
          </OptionBlock>
        )
      }
      return (
        <>
          {driftCount > 0 ? (
            <OptionBlock>
              <StatusLine
                tone="warning"
                icon={<AlertTriangle className="size-3.5" aria-hidden />}
              >
                {t("optionsChanged", { count: driftCount })}
              </StatusLine>
            </OptionBlock>
          ) : null}
          {gate.rows.map((row) => renderRow(row))}
        </>
      )
  }
}

/** The saved selection's names, read-only — shown when the options cannot be
 *  read (the agent is unavailable, the probe failed, or the agent would not
 *  switch to the saved model). A switch is named in the current locale from
 *  its stored value; the snapshot holds the label of the locale it was saved
 *  in. */
function SavedOptionLabels({ saved }: { saved: SavedAgentSelection | null }) {
  const t = useTranslations("AcpAgentSettings.multiAgent.assistants")
  const tm = useTranslations("AcpAgentSettings.multiAgent")
  if (!saved) return null
  const { label_snapshot: labels } = saved
  const switchLabel = (id: string, fallback: string) => {
    const stored = saved.agent_options.config_values?.[id]
    return stored === "true"
      ? tm("booleanOn")
      : stored === "false"
        ? tm("booleanOff")
        : fallback
  }
  const items = [
    ...(labels.mode ? [{ name: tm("modeLabel"), value: labels.mode }] : []),
    ...labels.options.map((o) => ({
      name: o.name,
      value:
        o.kind === "boolean" ? switchLabel(o.id, o.value_label) : o.value_label,
    })),
  ]
  if (items.length === 0) {
    return (
      <OptionBlock>
        <StatusLine tone="muted">{t("savedNoOptions")}</StatusLine>
      </OptionBlock>
    )
  }
  return (
    <OptionBlock>
      <p className="mb-2 text-xs font-medium text-muted-foreground">
        {t("savedOptions")}
      </p>
      <dl className="space-y-1.5">
        {items.map((item, idx) => (
          <div key={idx} className="flex justify-between gap-3 text-xs">
            <dt className="text-muted-foreground">{item.name}</dt>
            <dd className="truncate font-medium">{item.value}</dd>
          </div>
        ))}
      </dl>
    </OptionBlock>
  )
}
