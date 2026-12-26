// Which sources of an agent a form offers, and which one it holds: worked out
// from the sources listed and the value stored.

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
  type SourceSummary,
} from "@/lib/agent-contract"
import { findSource } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"

/** One source as a form lists it. */
export interface SourceChoice {
  id: AgentInstanceId
  name: string
  color: string | null
  /** Turned off: listed only while it is the one held, and not pickable. */
  off: boolean
  /** Held, but no longer there: not pickable. */
  removed: boolean
}

export interface SourceChoices {
  /** The sources turned on, in their order, then the one held when it is off
   *  or removed. "Automatic" is not among them: it is the value `null`. */
  options: SourceChoice[]
  /** The one held; `null`: picked by the rules. */
  selected: AgentInstanceId | null
  /** There is something to choose: two sources or more, or one held that
   *  can't be used. Never before they are read. */
  shown: boolean
}

/** The source `value` fixes for `kind`; `null`, by the rules, for none and for
 *  another agent's (the agent was changed since). */
export function sourceOfKind(
  kind: AgentType,
  value: AgentInstanceId | null | undefined
): AgentInstanceId | null {
  return value && parseAgentInstanceId(value)?.kind === kind ? value : null
}

/** The source a conversation of `kind` is on: one that names none is on the
 *  agent's own settings. */
export function conversationSourceOf(
  kind: AgentType,
  value: AgentInstanceId | null | undefined
): AgentInstanceId {
  return sourceOfKind(kind, value) ?? kind
}

/** Enough of a source nothing is known of to name it by its id. */
function unknownSource(id: AgentInstanceId): SourceSummary {
  const own = parseAgentInstanceId(id)?.slug === null
  return { id, source_type: own ? "own" : "provider" }
}

/** `id` as it is listed: the agent's own settings may be left out for the
 *  source they are the same as. */
export function listedAs(
  current: KindSources,
  id: AgentInstanceId
): AgentInstanceId {
  return findSource([current], id)?.id ?? id
}

/**
 * The sources of `current` turned on, in their order, with the ones of `held`
 * that are off among them and those that are gone after them. `label` names a
 * source.
 */
export function sourceOptions(
  current: KindSources,
  held: readonly AgentInstanceId[],
  label: (source: SourceSummary) => string
): SourceChoice[] {
  const choice = (source: SourceSummary, removed: boolean): SourceChoice => ({
    id: source.id,
    name: label(source),
    color: source.color ?? null,
    off: !removed && source.enabled !== true,
    removed,
  })
  const listed = current.sources
    .filter((source) => source.enabled === true || held.includes(source.id))
    .map((source) => choice(source, false))
  const gone = held
    .filter((id) => !listed.some((option) => option.id === id))
    .map((id) => choice(findSource([current], id) ?? unknownSource(id), true))
  return [...listed, ...gone]
}

/** Whether a source listed can be picked. */
export function canPick(choice: SourceChoice): boolean {
  return !choice.off && !choice.removed
}

/**
 * What a form offers for the kind of `current` (`null` until read) holding
 * `value`. `label` names a source.
 */
export function sourceChoices(
  current: KindSources | null,
  value: AgentInstanceId | null | undefined,
  label: (source: SourceSummary) => string
): SourceChoices {
  if (!current) return { options: [], selected: value ?? null, shown: false }
  const fixed = sourceOfKind(current.kind, value)
  const selected = fixed === null ? null : listedAs(current, fixed)
  const options = sourceOptions(
    current,
    selected === null ? [] : [selected],
    label
  )
  const usable = options.filter(canPick).length
  return { options, selected, shown: usable >= 2 || usable < options.length }
}
