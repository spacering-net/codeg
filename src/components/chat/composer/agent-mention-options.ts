import {
  findModelRow,
  modelScopeRows,
  optionValueLabel,
  rowOffers,
  type OptionRow,
} from "@/components/settings/agent-options-editor"
import { configOptionAt } from "@/lib/config-option-values"
import { isModeOption } from "@/lib/expected-settings"
import type { KnownAgentOptions } from "@/lib/known-agent-options"
import {
  isModelConfigOption,
  MODEL_CONFIG_OPTION_ID,
} from "@/lib/model-config-groups"
import {
  buildSessionSettings,
  type SessionSetting,
  type SessionSettingTarget,
} from "@/lib/session-settings"
import type { AgentOptionsSnapshot, SessionConfigOptionInfo } from "@/lib/types"

import type { AgentPicks } from "./reference-uri"

// What can be picked for an agent mentioned with `@`: all that can be set in a
// conversation of its own, for this one piece of work. What it may do without
// asking is among them only because the user picks it here: the backend takes
// that from the user's own message, not from the agent's word
// (`acp/collab/options.rs`).

/** The option a model list hangs off. The backend sets the one of this id
 *  before the model. */
export const PROVIDER_OPTION_ID = "provider"

export type MentionRow = OptionRow

/** What a link calls the mode of an agent that has modes beside its options. */
const MODE_KEY = "mode"

const THOUGHT_LEVEL = "thought_level"

/** What a link calls the setting of `row`. */
function keyOf(row: MentionRow): string {
  return row.kind === "mode" ? MODE_KEY : row.id
}

/** Whether the row is what the agent may do without asking, which follows the
 *  conversation it is started from until it is picked. */
export function isModeRow(row: MentionRow): boolean {
  return row.kind === "mode" || isModeOption(row.option)
}

function isThoughtLevel(option: SessionConfigOptionInfo): boolean {
  return option.category === THOUGHT_LEVEL
}

/** The rows of an agent's options in the order they are set in, and read in
 *  the mention: the provider, the model, what goes by them, the rest. */
export function mentionRows(rows: readonly OptionRow[]): MentionRow[] {
  const model = findModelRow(rows)
  const scope = modelScopeRows(rows)
  const place = (row: MentionRow) => {
    if (row.id === PROVIDER_OPTION_ID && scope.includes(row)) return 0
    if (row === model) return 1
    if (isModeRow(row)) return 3
    return row.kind !== "mode" && isThoughtLevel(row.option) ? 2 : 4
  }
  return rows
    .filter((row) => row.kind !== "select" || !row.empty)
    .sort((a, b) => place(a) - place(b))
}

/** Names a link may use for an option whose id is another, as the backend
 *  reads them. */
const CATEGORY_OF_KEY: Readonly<Record<string, string>> = {
  model: "model",
  effort: THOUGHT_LEVEL,
  reasoning_effort: THOUGHT_LEVEL,
  thought_level: THOUGHT_LEVEL,
}

function rowOf(
  rows: readonly MentionRow[],
  key: string
): MentionRow | undefined {
  const category = CATEGORY_OF_KEY[key]
  return (
    rows.find((row) => keyOf(row) === key) ??
    (category
      ? rows.find(
          (row) => row.kind !== "mode" && row.option.category === category
        )
      : undefined)
  )
}

/** The value picked for `row`, or `null`. */
export function pickOf(
  rows: readonly MentionRow[],
  picks: AgentPicks,
  row: MentionRow
): string | null {
  return picks.find(([key]) => rowOf(rows, key) === row)?.[1] ?? null
}

/**
 * `picks` with `row` on `value`, or back on its default (`null`). Another
 * provider has models of its own, so nothing picked before stays; of another
 * model's levels, where the agent names them, a level it lacks goes.
 * `defaultModel` is what the model is on when none is picked.
 */
export function withPick(
  rows: readonly MentionRow[],
  picks: AgentPicks,
  row: MentionRow,
  value: string | null,
  defaultModel: string | null
): AgentPicks {
  const model = findModelRow(rows)
  const levels =
    row === model && row.kind !== "mode"
      ? modelLevels(row.option, value ?? defaultModel)
      : null
  const kept = picks.filter(([key, old]) => {
    const of = rowOf(rows, key)
    if (of === row || row.id === PROVIDER_OPTION_ID) return false
    const isLevel = of && of.kind !== "mode" && isThoughtLevel(of.option)
    return !(levels && isLevel && !levels.includes(old))
  })
  const next = value === null ? kept : [...kept, [keyOf(row), value] as const]
  const place = (key: string) => {
    const of = rowOf(rows, key)
    return of ? rows.indexOf(of) : rows.length
  }
  return [...next].sort(([a], [b]) => place(a) - place(b))
}

/** Those of `picks` that `rows` offer. */
export function offeredPicks(
  rows: readonly MentionRow[],
  picks: AgentPicks
): AgentPicks {
  return picks.filter(([key, value]) => {
    const row = rowOf(rows, key)
    return row !== undefined && rowOffers(row, value)
  })
}

/** Whether anything is picked that can go by the model. */
export function picksBeyondModel(
  rows: readonly MentionRow[],
  picks: AgentPicks
): boolean {
  const model = findModelRow(rows)
  return picks.some(([key]) => {
    const row = rowOf(rows, key)
    if (row === undefined) return true
    return row !== model && row.id !== PROVIDER_OPTION_ID && !isModeRow(row)
  })
}

/**
 * The levels `model` has, by the model option itself: `null` where it doesn't
 * say, none for a model without any.
 */
export function modelLevels(
  modelOption: SessionConfigOptionInfo,
  model: string | null
): readonly string[] | null {
  if (model === null || modelOption.kind.type !== "select") return null
  const { options } = modelOption.kind
  if (!options.some((entry) => entry.reasoning_efforts)) return null
  const entry = options.find((one) => one.value === model)
  return entry ? (entry.reasoning_efforts?.values ?? []) : null
}

/**
 * What an agent offers on `model` by what is remembered of it: the last
 * session's options, with the levels that model has. For one picked here,
 * also what earlier sessions had and the last one's model didn't.
 */
export function knownOptionsFor(
  known: KnownAgentOptions,
  model: string | null,
  picked: boolean
): SessionConfigOptionInfo[] {
  const all = [...known.options, ...known.others]
  const modelOption =
    all.find((option) => option.id === MODEL_CONFIG_OPTION_ID) ??
    all.find(isModelConfigOption)
  const levels = modelOption ? modelLevels(modelOption, model) : null
  const others = known.others.filter(
    (option) => picked || (levels !== null && isThoughtLevel(option))
  )
  return [...known.options, ...others].flatMap((option) => {
    const { kind } = option
    if (levels === null || !isThoughtLevel(option) || kind.type !== "select") {
      return [option]
    }
    if (levels.length === 0) return []
    const options = levels.map(
      (level) =>
        kind.options.find((choice) => choice.value === level) ?? {
          value: level,
          name: level.charAt(0).toUpperCase() + level.slice(1),
        }
    )
    return [{ ...option, kind: { ...kind, options, groups: [] } }]
  })
}

/** {@link knownOptionsFor}, with the modes of an agent that has no options. */
export function knownSnapshotFor(
  known: KnownAgentOptions,
  model: string | null,
  picked: boolean
): Pick<AgentOptionsSnapshot, "modes" | "config_options"> {
  const config_options = knownOptionsFor(known, model, picked)
  const modes =
    known.modes.length > 0
      ? { current_mode_id: "", available_modes: [...known.modes] }
      : null
  return { modes, config_options }
}

/**
 * What of `values` holds where `set` is set as well: another provider changes
 * what the model is on, and another model what everything else is on.
 */
export function valuesBeside(
  values: Readonly<Record<string, string>>,
  set: Readonly<Record<string, string>>
): Record<string, string> {
  const rank = (id: string) =>
    id === PROVIDER_OPTION_ID ? 0 : id === MODEL_CONFIG_OPTION_ID ? 1 : 2
  const first = Math.min(2, ...Object.keys(set).map(rank))
  return Object.fromEntries(
    Object.entries(values).filter(([id]) => rank(id) <= first)
  )
}

const SEPARATOR = " · "

/** Whether the row is only on or off. Such a value says nothing without the
 *  option's name. */
function isToggle(row: MentionRow): boolean {
  if (row.kind === "boolean") return true
  if (row.kind === "mode") return false
  const values = row.groups.flatMap((group) =>
    group.options.map((option) => option.value.toLowerCase())
  )
  return values.every((value) =>
    ["on", "off", "true", "false", "default"].includes(value)
  )
}

/** What the mention's panel sets, as the composer's reads (`valueOf`: what a row
 *  is on, `null` while that isn't known; `unset`: what it reads as then). */
export function mentionSettings(
  rows: readonly MentionRow[],
  valueOf: (row: MentionRow) => string | null,
  words: { mode: string; unset: (row: MentionRow) => string }
): SessionSetting[] {
  const modes = rows.find((row) => row.kind === "mode")
  const settings = buildSessionSettings({
    configOptions: rows.flatMap((row) =>
      row.kind === "mode"
        ? []
        : [configOptionAt(row.option, valueOf(row) ?? "")]
    ),
    modes: modes?.modes ?? [],
    currentModeId: modes ? (valueOf(modes) ?? "") : null,
    modeTitle: words.mode,
  })
  return settings.map((setting) => {
    const row = rowOfSetting(rows, setting.target)
    return setting.kind === "switch" || !row || valueOf(row) !== null
      ? setting
      : { ...setting, currentLabel: words.unset(row) }
  })
}

/** The row that `target` sets. */
export function rowOfSetting(
  rows: readonly MentionRow[],
  target: SessionSettingTarget
): MentionRow | undefined {
  return rows.find((row) =>
    target.type === "mode"
      ? row.kind === "mode"
      : row.kind !== "mode" && row.id === target.configId
  )
}

/** What each pick reads as: its value's name, or a switch's own. */
export function pickLabels(
  rows: readonly MentionRow[],
  picks: AgentPicks,
  toggleLabels: { on: string; off: string }
): string[] {
  return picks.map(([key, value]) => {
    const row = rowOf(rows, key)
    if (!row) return value
    const shown = optionValueLabel(row, value, toggleLabels) ?? value
    if (row.kind === "mode" || !isToggle(row)) return shown
    return ["on", "true"].includes(value.toLowerCase())
      ? row.option.name
      : `${row.option.name}: ${shown}`
  })
}

/**
 * What the mention reads as: the agent's name, then each pick ("Codex ·
 * GPT-6.3 Astra · High"). `label` is what it read as with `before` picked.
 */
export function mentionLabel(
  label: string,
  before: AgentPicks,
  rows: readonly MentionRow[],
  picks: AgentPicks,
  toggleLabels: { on: string; off: string }
): string {
  const end = before.length > 0 ? label.indexOf(SEPARATOR) : -1
  const name = end > 0 ? label.slice(0, end) : label
  return [name, ...pickLabels(rows, picks, toggleLabels)].join(SEPARATOR)
}
