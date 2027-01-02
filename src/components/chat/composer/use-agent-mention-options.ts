"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
} from "react"

import { useAgentOptions } from "@/components/automations/use-agent-options"
import {
  findModelRow,
  rowOffers,
  useOptionRows,
} from "@/components/settings/agent-options-editor"
import { getDelegationSettings, type DelegationSettings } from "@/lib/api"
import { configOptionValue } from "@/lib/config-option-values"
import { settingValuesOf } from "@/lib/expected-settings"
import {
  getKnownAgentOptions,
  knownStartIn,
  subscribeKnownAgentOptions,
} from "@/lib/known-agent-options"
import { MODEL_CONFIG_OPTION_ID } from "@/lib/model-config-groups"
import { getSavedPrefsForConnect } from "@/lib/selector-prefs-storage"
import type { AgentOptionsSnapshot, AgentType } from "@/lib/types"

import {
  isModeRow,
  knownSnapshotFor,
  mentionRows,
  offeredPicks,
  picksBeyondModel,
  PROVIDER_OPTION_ID,
  valuesBeside,
  withPick,
  type MentionRow,
} from "./agent-mention-options"
import {
  agentPicksOf,
  buildAgentReferenceUri,
  type AgentPicks,
} from "./reference-uri"

const NO_ROWS: MentionRow[] = []
/** The options the others hang off, in order. */
const SCOPE = [PROVIDER_OPTION_ID, MODEL_CONFIG_OPTION_ID] as const
const ALSO_APPLY = [PROVIDER_OPTION_ID]

/** The "Agent defaults" of the settings, which an agent started by another one
 *  begins with: `undefined` until read, `null` where they can't be. */
function useAgentDefaults(
  open: boolean
): DelegationSettings | null | undefined {
  const [settings, setSettings] = useState<
    DelegationSettings | null | undefined
  >(undefined)
  useEffect(() => {
    if (!open) return
    let gone = false
    getDelegationSettings().then(
      (read) => {
        if (!gone) setSettings(read)
      },
      () => {
        if (!gone) setSettings((before) => before ?? null)
      }
    )
    return () => {
      gone = true
    }
  }, [open])
  return settings
}

export interface AgentMentionOptions {
  rows: MentionRow[]
  picks: AgentPicks
  /** What `row` is on with nothing picked for it; `null` while that can't be
   *  said, and for a mode that follows the conversation's. */
  defaultOf: (row: MentionRow) => string | null
  /** Rows are still to come. */
  loading: boolean
  /** Why they won't. */
  error: string | null
  retry: () => void
  pick: (row: MentionRow, value: string | null) => void
  /** Back to nothing picked. */
  reset: () => void
}

/**
 * What can be picked for the agent a mention's link (`uri`) names, and what is.
 *
 * It is there at once from what the agent's last session offered. The agent is
 * only asked (a short session of its own) for what that doesn't say: anything,
 * for an agent never seen here; what it is on by itself; what goes with another
 * model or provider. A level the picked model turns out not to have is then
 * taken back, also when the list has been closed meanwhile.
 */
export function useAgentMentionOptions({
  agentType,
  uri,
  open,
  onPicks,
}: {
  agentType: AgentType
  uri: string
  open: boolean
  onPicks: (picks: AgentPicks, rows: readonly MentionRow[]) => void
}): AgentMentionOptions {
  const picks = useMemo(() => agentPicksOf(uri), [uri])
  // The link whose picks are still to be held against what its model has.
  const [unchecked, setUnchecked] = useState<string | null>(null)

  const settings = useAgentDefaults(open)
  const read = settings !== undefined
  const configured = settings?.agent_defaults?.[agentType]
  const source = configured?.agent_instance ?? null
  const configuredValues = configured?.config_values

  const getKnown = useCallback(
    () => (read ? getKnownAgentOptions(agentType, source) : null),
    [agentType, read, source]
  )
  const known = useSyncExternalStore(
    subscribeKnownAgentOptions,
    getKnown,
    getKnown
  )

  const picked = useMemo(() => new Map(picks), [picks])
  const changed = SCOPE.some((id) => picked.has(id))
  // What it is asked with: what is picked, over what the settings say. Their
  // model may not be another provider's.
  const asked = useMemo(() => {
    const values: Record<string, string> = {}
    for (const id of SCOPE) {
      const ofSettings =
        id === MODEL_CONFIG_OPTION_ID && picked.has(PROVIDER_OPTION_ID)
          ? undefined
          : configuredValues?.[id]
      const value = picked.get(id) ?? ofSettings
      if (value) values[id] = value
    }
    return values
  }, [configuredValues, picked])

  // What a new conversation last began with is the agent's own, but for what
  // the user has set for new conversations, and what goes by that.
  const begun = useMemo(() => {
    const start = known ? knownStartIn(known, null) : null
    if (!start) return null
    const saved = getSavedPrefsForConnect(agentType).configValues ?? {}
    return Object.fromEntries(
      Object.entries(valuesBeside(start.options, saved)).filter(
        ([id]) => saved[id] === undefined
      )
    )
  }, [agentType, known])
  // The agent's own answer with nothing set, kept for when something is.
  const [plain, setPlain] = useState<{
    source: string | null
    snapshot: AgentOptionsSnapshot
  } | null>(null)
  const own = useMemo(() => {
    const values =
      plain?.source === source
        ? settingValuesOf(null, plain.snapshot.config_options).options
        : begun
    return values ? valuesBeside(values, asked) : {}
  }, [asked, begun, plain, source])

  const effectiveModel =
    asked[MODEL_CONFIG_OPTION_ID] ?? own[MODEL_CONFIG_OPTION_ID] ?? null
  const remembered = useMemo(
    () => (known ? knownSnapshotFor(known, effectiveModel, changed) : null),
    [changed, effectiveModel, known]
  )
  const rememberedRows = useOptionRows(agentType, remembered)

  const defaultIn = (
    row: MentionRow,
    answer: AgentOptionsSnapshot | null
  ): string | null => {
    if (isModeRow(row)) {
      const mode = configuredValues?.[row.id] ?? configured?.mode_id
      return mode && rowOffers(row, mode) ? mode : null
    }
    const set = configuredValues?.[row.id]
    if (set !== undefined && rowOffers(row, set)) return set
    if (answer && row.kind !== "mode" && asked[row.id] === undefined) {
      return configOptionValue(row.option) || null
    }
    return own[row.id] ?? null
  }

  const untold =
    rememberedRows === null ||
    mentionRows(rememberedRows).some(
      (row) => !isModeRow(row) && defaultIn(row, null) === null
    )
  const asks = read && ((open && (untold || changed)) || unchecked === uri)
  const probe = useAgentOptions(
    agentType,
    null,
    asks,
    asked,
    ALSO_APPLY,
    source
  )
  const answer = probe.current ? probe.snapshot : null
  if (answer && Object.keys(asked).length === 0 && plain?.snapshot !== answer) {
    setPlain({ source, snapshot: answer })
  }
  const answerRows = useOptionRows(agentType, answer)

  const rows = useMemo(() => {
    const all = answerRows ?? rememberedRows
    if (!all) return NO_ROWS
    const offered = mentionRows(all)
    // The rest is the last provider's until the agent has answered.
    return answerRows || !picked.has(PROVIDER_OPTION_ID)
      ? offered
      : offered.filter((row) => row.id === PROVIDER_OPTION_ID)
  }, [answerRows, picked, rememberedRows])

  const settled = answer !== null || probe.error !== null
  const incomplete = rememberedRows === null || picked.has(PROVIDER_OPTION_ID)

  // One the agent didn't take isn't what it answered for.
  const checked =
    unchecked === uri &&
    answerRows !== null &&
    !answer?.unapplied_config_ids?.length
  useEffect(() => {
    if (!checked) return
    const offered = offeredPicks(rows, picks)
    if (offered.length < picks.length) onPicks(offered, rows)
  }, [checked, onPicks, picks, rows])

  const pick = (row: MentionRow, value: string | null) => {
    const model = findModelRow(rows)
    const next = withPick(
      rows,
      picks,
      row,
      value,
      row === model ? defaultIn(row, answer) : null
    )
    const goesWithIt = row === model || row.id === PROVIDER_OPTION_ID
    // Until the agent has answered, a level is picked from a remembered list.
    const guessed = asks && answer === null
    setUnchecked(
      (goesWithIt || guessed || unchecked === uri) &&
        picksBeyondModel(rows, next)
        ? buildAgentReferenceUri(agentType, next)
        : null
    )
    onPicks(next, rows)
  }

  return {
    rows,
    picks,
    defaultOf: (row) => defaultIn(row, answer),
    loading: !settled && (!read || incomplete),
    error: answer === null && (incomplete || changed) ? probe.error : null,
    retry: probe.reload,
    pick,
    reset: () => onPicks([], rows),
  }
}
