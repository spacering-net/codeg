import {
  configOptionAt,
  configOptionOffers,
  configOptionValue,
} from "@/lib/config-option-values"
import type {
  KnownAgentOptions,
  SettingValues,
} from "@/lib/known-agent-options"
import { isModelConfigOption } from "@/lib/model-config-groups"
import type { SessionConfigOptionInfo, SessionModeStateInfo } from "@/lib/types"

// The settings of a session that isn't up yet: what its agent is known to
// offer, on the values it will come up with. A value nobody can say is left
// blank rather than guessed, as a wrong one that corrects itself a moment
// later is worse than none.

export function isModeOption(option: SessionConfigOptionInfo): boolean {
  return option.category === "mode" || option.id === "mode"
}

/** The value `values` holds for an option. An agent whose mode is one of its
 *  options may have it recorded as the mode only. */
function valueIn(
  option: SessionConfigOptionInfo,
  values: SettingValues
): string | undefined {
  const own = values.options[option.id]
  if (own !== undefined) return own
  return isModeOption(option) ? (values.mode ?? undefined) : undefined
}

/** Whether an option can be shown with no value: a choice with none marked,
 *  but not a switch (one of two that isn't the model or the mode may be one),
 *  which would claim "off". */
function canBeBlank(option: SessionConfigOptionInfo): boolean {
  if (option.kind.type !== "select") return false
  return (
    isModelConfigOption(option) ||
    isModeOption(option) ||
    option.kind.options.length > 2
  )
}

/**
 * `known`'s options on `values`; `null` when those can't be said. Which ones
 * a session has goes by its model, so one that `values` says nothing of isn't
 * there: only the model itself always is. `defaults` go over them where the
 * agent offers them, as they do when a new conversation begins.
 */
export function expectedOptions(
  known: KnownAgentOptions,
  values: SettingValues | null,
  defaults: Readonly<Record<string, string>> = {}
): SessionConfigOptionInfo[] {
  const has = (option: SessionConfigOptionInfo) =>
    values === null ||
    isModelConfigOption(option) ||
    valueIn(option, values) !== undefined
  const listed =
    values === null ? known.options : [...known.options, ...known.others]
  return listed.filter(has).flatMap((option) => {
    const preferred = defaults[option.id]
    const value =
      preferred !== undefined && configOptionOffers(option, preferred)
        ? preferred
        : values
          ? valueIn(option, values)
          : undefined
    if (value !== undefined) return [configOptionAt(option, value)]
    return canBeBlank(option) ? [option] : []
  })
}

/** `known`'s modes on the first of `picks` that is one; `null` when none is,
 *  since a mode always reads as one of the list. */
export function expectedModes(
  known: KnownAgentOptions,
  ...picks: readonly (string | null | undefined)[]
): SessionModeStateInfo | null {
  const current = picks.find((pick) =>
    known.modes.some((mode) => mode.id === pick)
  )
  return current == null
    ? null
    : { current_mode_id: current, available_modes: [...known.modes] }
}

/** `options` with the picks laid over them that they offer. */
export function optionsWithPicks(
  options: SessionConfigOptionInfo[],
  picks: Readonly<Record<string, string>>
): SessionConfigOptionInfo[] {
  return options.map((option) => {
    const pick = picks[option.id]
    return pick !== undefined && configOptionOffers(option, pick)
      ? configOptionAt(option, pick)
      : option
  })
}

/** What a session is set to, from what it publishes. */
export function settingValuesOf(
  modes: SessionModeStateInfo | null,
  options: readonly SessionConfigOptionInfo[] | null
): SettingValues {
  const values: Record<string, string> = {}
  for (const option of options ?? []) {
    const value = configOptionValue(option)
    if (value) values[option.id] = value
  }
  return { mode: modes?.current_mode_id ?? null, options: values }
}
