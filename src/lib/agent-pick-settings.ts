import type {
  AgentOption,
  ConversationSettings,
  SwitchStart,
} from "@/lib/agent-contract"
import { configOptionOffers } from "@/lib/config-option-values"
import {
  expectedModes,
  expectedOptions,
  isModeOption,
  optionsWithPicks,
} from "@/lib/expected-settings"
import { knownStartIn, type KnownAgentOptions } from "@/lib/known-agent-options"
import {
  isModelConfigOption,
  MODEL_CONFIG_OPTION_ID,
} from "@/lib/model-config-groups"
import { getSavedPrefsForConnect } from "@/lib/selector-prefs-storage"
import type {
  AgentType,
  SessionConfigOptionInfo,
  SessionModeStateInfo,
} from "@/lib/types"

// The settings of an agent picked for an open conversation's next message. It
// has no session yet, and none is opened to ask: it begins with what the
// conversation last had there, which the backend knows, else as a new
// conversation of it does.

type Values = Readonly<Record<string, string>>

export interface AgentPick {
  agent: AgentType
  /** What was set for it. */
  model: string | null
  start: SwitchStart | null
  /** What it begins with else; `null` until it is read. */
  option: AgentOption | null
  /** The backend hasn't answered yet: `defaultsForPick` aren't in `start`. */
  saving: boolean
}

function allOf(known: KnownAgentOptions): SessionConfigOptionInfo[] {
  return [...known.options, ...known.others]
}

function savedValues(agent: AgentType): Values {
  return getSavedPrefsForConnect(agent).configValues ?? {}
}

/** What the conversation was last set to there; `null` when that is nothing. */
function lastThere(option: AgentOption): Values | null {
  const values = option.start?.options
  return values && Object.keys(values).length > 0 ? values : null
}

/**
 * The user's own defaults for new conversations that go along with the pick
 * of an agent the conversation has no settings of, by option id: they are kept
 * in this app, where the backend can't look. Only the model and the effort: any
 * other might have the agent do more without asking than the conversation's
 * does now.
 */
export function defaultsForPick(
  option: AgentOption,
  known: KnownAgentOptions | null
): Record<string, string> {
  const defaults: Record<string, string> = {}
  if (known === null || lastThere(option)) return defaults
  const saved = savedValues(option.agent)
  for (const one of allOf(known)) {
    const goes = isModelConfigOption(one)
      ? !option.model
      : one.category === "thought_level"
    const value = saved[one.id]
    if (goes && value !== undefined && configOptionOffers(one, value)) {
      defaults[one.id] = value
    }
  }
  return defaults
}

/** What new conversations begin with, without what the user's defaults for
 *  those set: they don't go along by themselves. */
function likeNewOnes(
  known: KnownAgentOptions,
  agent: AgentType,
  folder: string | null
): Values | null {
  const start = knownStartIn(known, folder)
  if (!start) return null
  const saved = savedValues(agent)
  return Object.fromEntries(
    Object.entries(start.options).filter(([id]) => !(id in saved))
  )
}

/**
 * `known`'s modes and options as the agent will begin with them. `before`: what
 * this app remembers of the conversation there, for as long as the backend
 * hasn't said. Without a mode anybody named, `current_mode_id` is empty: the
 * user has to pick one.
 */
export function expectedAtPick(
  known: KnownAgentOptions,
  pick: AgentPick,
  folder: string | null,
  before: ConversationSettings | undefined
): {
  modes: SessionModeStateInfo | null
  options: SessionConfigOptionInfo[]
} {
  const { agent, model, start, option, saving } = pick
  const begins = option
    ? (lastThere(option) ?? likeNewOnes(known, agent, folder))
    : (before?.options ?? null)

  const set: Record<string, string> = {}
  if (option?.model) set[MODEL_CONFIG_OPTION_ID] = option.model
  if (option && saving) Object.assign(set, defaultsForPick(option, known))
  Object.assign(set, start?.options)
  if (model) set[MODEL_CONFIG_OPTION_ID] = model

  // Of the mode only what was set or the backend says counts: one it had, or
  // new conversations begin in, may do more without asking.
  const mode = start?.mode ?? option?.start?.mode
  for (const { id } of known.options.filter(isModeOption)) {
    set[id] = mode ?? ""
  }
  const values = begins && { ...begins, ...set }

  return {
    modes:
      expectedModes(known, mode) ??
      (known.modes.length > 0
        ? { current_mode_id: "", available_modes: [...known.modes] }
        : null),
    options: optionsWithPicks(
      expectedOptions(known, values && { mode: null, options: values }),
      set
    ),
  }
}
