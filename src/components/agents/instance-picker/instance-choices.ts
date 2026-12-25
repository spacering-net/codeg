// Which accounts (instances) of an agent a picker offers, and which one it
// holds: worked out from the instances listed and the value stored.

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type InstanceSummary,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

/** One account as a picker lists it. */
export interface InstanceChoice {
  id: AgentInstanceId
  /** The default account is named after its agent; an added one by its own
   *  name, or its slug when it has none. Empty for a removed one. */
  name: string
  color: string | null
  isDefault: boolean
  /** Turned off: listed only while it is the one picked, and not pickable. */
  off: boolean
  /** Stored, but no longer there: "Removed account", not pickable. */
  removed: boolean
}

export interface InstanceChoices {
  /** The default account first, then the added ones in their stored order,
   *  then a removed one that is still the value. */
  options: InstanceChoice[]
  /** The value as the picker holds it, one of `options` once read. */
  selected: AgentInstanceId
  /** The kind has two accounts or more to tell apart: the choice is shown.
   *  Never before the accounts are read. */
  shown: boolean
}

export function isDefaultInstance(id: AgentInstanceId): boolean {
  return !id.includes("@")
}

/** The instances of `kind` that are not deleted, in the order given. */
export function liveInstancesOfKind(
  instances: readonly InstanceSummary[],
  kind: AgentType
): InstanceSummary[] {
  return instances.filter(
    (instance) =>
      !instance.removed_at && parseAgentInstanceId(instance.id)?.kind === kind
  )
}

/**
 * The account `value` names for `kind`: itself when it is one of `kind`'s,
 * else the kind's default account (absent, empty, or another agent's).
 */
export function instanceOf(
  kind: AgentType,
  value: AgentInstanceId | null | undefined
): AgentInstanceId {
  if (!value) return kind
  return parseAgentInstanceId(value)?.kind === kind ? value : kind
}

/**
 * An account picked here and not saved yet, as it is saved for `kind`:
 * itself while it is one of `kind`'s, the kind's default account once the
 * kind shown is another (the agent was changed, or swapped for one that can
 * run). One deleted since stays picked, as a stored one does — shown as
 * removed until the user picks again, never quietly made the default one.
 * `null` — nothing picked — stays `null`.
 */
export function reconcileInstancePick(
  kind: AgentType,
  pick: AgentInstanceId | null
): AgentInstanceId | null {
  return pick === null ? null : instanceOf(kind, pick)
}

function choiceOf(kind: AgentType, instance: InstanceSummary): InstanceChoice {
  const isDefault = isDefaultInstance(instance.id)
  const slug = parseAgentInstanceId(instance.id)?.slug ?? instance.id
  return {
    id: instance.id,
    name: isDefault ? getAgentLabel(kind) : instance.name || slug,
    color: instance.color ?? null,
    isDefault,
    // Absent flags are `false` on the wire (serde skips them when false).
    off: !isDefault && instance.enabled !== true,
    removed: false,
  }
}

/**
 * What a picker offers for `kind` holding `value`: the default account
 * always (what a removed one falls back to), the added accounts turned on,
 * and the one held whatever it is — off, or removed. `instances` is `null`
 * until they are read; nothing is shown then.
 */
export function instanceChoices(
  kind: AgentType,
  instances: readonly InstanceSummary[] | null,
  value: AgentInstanceId | null | undefined
): InstanceChoices {
  const selected = instanceOf(kind, value)
  if (instances === null) return { options: [], selected, shown: false }
  const live = liveInstancesOfKind(instances, kind)
  const listedDefault = live.find((instance) => instance.id === kind)
  const options: InstanceChoice[] = [
    listedDefault
      ? choiceOf(kind, listedDefault)
      : {
          id: kind,
          name: getAgentLabel(kind),
          color: null,
          isDefault: true,
          off: false,
          removed: false,
        },
  ]
  for (const instance of live) {
    if (isDefaultInstance(instance.id)) continue
    const choice = choiceOf(kind, instance)
    if (!choice.off || choice.id === selected) options.push(choice)
  }
  if (!options.some((choice) => choice.id === selected)) {
    options.push({
      id: selected,
      name: "",
      color: null,
      isDefault: false,
      off: false,
      removed: true,
    })
  }
  return { options, selected, shown: options.length >= 2 }
}
