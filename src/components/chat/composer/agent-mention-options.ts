import {
  findModelRow,
  modelScopeRows,
  optionValueLabel,
  rowOffers,
  type OptionRow,
} from "@/components/settings/agent-options-editor"
import { isModeOption } from "@/lib/expected-settings"
import type { KnownAgentOptions } from "@/lib/known-agent-options"
import {
  isModelConfigOption,
  MODEL_CONFIG_OPTION_ID,
} from "@/lib/model-config-groups"
import type { SessionConfigOptionInfo } from "@/lib/types"

import type { AgentPicks } from "./reference-uri"

// What can be picked for an agent mentioned with `@`: its model, how hard it
// thinks, its speed, and the provider its models hang off. Never what it may do
// without asking, which follows the conversation it is started from; the backend
// refuses that here too (`acp/collab/options.rs`).

/** The option a model list hangs off. The backend sets the one of this id
 *  before the model. */
export const PROVIDER_OPTION_ID = "provider"

export type MentionRow = Exclude<OptionRow, { kind: "mode" }>

const THOUGHT_LEVEL = "thought_level"

function isThoughtLevel(option: SessionConfigOptionInfo): boolean {
  return option.category === THOUGHT_LEVEL
}

/** The rows of an agent's options that can be picked for a mention, in the
 *  order they are set in: the provider, the model, what goes by them. */
export function mentionRows(rows: readonly OptionRow[]): MentionRow[] {
  const model = findModelRow(rows)
  const scope = modelScopeRows(rows)
  const picked = rows.filter((row): row is MentionRow => {
    if (row.kind === "mode" || isModeOption(row.option)) return false
    if (row.kind === "select" && row.empty) return false
    return (
      row === model ||
      isThoughtLevel(row.option) ||
      row.option.category === "speed" ||
      (row.id === PROVIDER_OPTION_ID && scope.includes(row))
    )
  })
  const place = (row: MentionRow) =>
    row.id === PROVIDER_OPTION_ID ? 0 : row === model ? 1 : 2
  return picked.sort((a, b) => place(a) - place(b))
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
    rows.find((row) => row.id === key) ??
    (category
      ? rows.find((row) => row.option.category === category)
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
    row === model ? modelLevels(row.option, value ?? defaultModel) : null
  const kept = picks.filter(([key, old]) => {
    const of = rowOf(rows, key)
    if (of === row || row.id === PROVIDER_OPTION_ID) return false
    return !(levels && of && isThoughtLevel(of.option) && !levels.includes(old))
  })
  const next = value === null ? kept : [...kept, [row.id, value] as const]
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
    return row === undefined || (row !== model && row.id !== PROVIDER_OPTION_ID)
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
  const values = row.groups.flatMap((group) =>
    group.options.map((option) => option.value.toLowerCase())
  )
  return values.every((value) =>
    ["on", "off", "true", "false", "default"].includes(value)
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
    if (!isToggle(row)) return shown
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
