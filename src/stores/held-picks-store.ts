import { create } from "zustand"

import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"

/** The agent settings picked in a composer while no session could take them:
 *  it was still coming up, or had dropped. */
export interface HeldPicks {
  /** What they were picked for; another agent or source has its own list. */
  agentType: AgentType
  /** `null`: not known yet when they were picked. */
  source: AgentInstanceId | null
  /** By option id, in the order they were picked. */
  options: Readonly<Record<string, string>>
  /** The mode, of a conversation; a draft keeps its own. */
  mode: string | null
}

interface HeldPicksStore {
  /** By the surface's connection key. Kept outside the view, which may be
   *  remounted meanwhile (a tab dragged to another group). */
  picks: Readonly<Record<string, HeldPicks>>
}

export const useHeldPicksStore = create<HeldPicksStore>(() => ({ picks: {} }))

type PickedFor = Pick<HeldPicks, "agentType" | "source">

/** Whether they are picks for `of`, as far as either says its source. */
export function heldFor(held: HeldPicks, of: PickedFor): boolean {
  return (
    held.agentType === of.agentType &&
    (held.source === null || of.source === null || held.source === of.source)
  )
}

function put(
  contextKey: string,
  of: PickedFor,
  change: (held: HeldPicks) => HeldPicks
): void {
  useHeldPicksStore.setState(({ picks }) => {
    const held = picks[contextKey]
    const base =
      held && heldFor(held, of)
        ? { ...held, source: held.source ?? of.source }
        : { ...of, options: {}, mode: null }
    return { picks: { ...picks, [contextKey]: change(base) } }
  })
}

export function holdOption(
  contextKey: string,
  of: PickedFor,
  id: string,
  value: string
): void {
  put(contextKey, of, (held) => {
    const options = { ...held.options }
    // Last in the order again: one pick can change what another offers.
    delete options[id]
    options[id] = value
    return { ...held, options }
  })
}

export function holdMode(
  contextKey: string,
  of: PickedFor,
  mode: string
): void {
  put(contextKey, of, (held) => ({ ...held, mode }))
}

function take(
  contextKey: string,
  change: (held: HeldPicks) => HeldPicks | null
): void {
  useHeldPicksStore.setState((state) => {
    const held = state.picks[contextKey]
    if (!held) return state
    const left = change(held)
    if (left === held) return state
    const picks = { ...state.picks }
    if (left && (left.mode !== null || Object.keys(left.options).length > 0)) {
      picks[contextKey] = left
    } else {
      delete picks[contextKey]
    }
    return { picks }
  })
}

/** The session has this one. Another value picked meanwhile stays. */
export function dropHeldOption(
  contextKey: string,
  id: string,
  value: string
): void {
  take(contextKey, (held) => {
    if (held.options[id] !== value) return held
    const options = { ...held.options }
    delete options[id]
    return { ...held, options }
  })
}

export function dropHeldMode(contextKey: string, mode: string): void {
  take(contextKey, (held) =>
    held.mode === mode ? { ...held, mode: null } : held
  )
}

export function dropHeldPicks(contextKey: string): void {
  take(contextKey, () => null)
}

/** Test-only: nothing is held. */
export function resetHeldPicksForTest(): void {
  useHeldPicksStore.setState({ picks: {} })
}
