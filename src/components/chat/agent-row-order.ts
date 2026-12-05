import { acpReorderAgents } from "@/lib/api"
import type { AgentType } from "@/lib/types"

interface OrderedAgent {
  agent_type: AgentType
  enabled: boolean
}

/**
 * The full agent order to save after the agent selector's row was rearranged
 * by drag, or `null` when the drag changed nothing.
 *
 * `all` is the whole registry in its current order — DISABLED agents included.
 * The backend's reorder writes `sort_order = index` for exactly the types it is
 * handed and leaves the rest alone, so saving only the row's agents would give
 * them indexes that collide with the agents the row never showed.
 *
 * `row` is the pills in their dropped order: the visible part of the row only,
 * since the agents folded into the "more" popover can't be dragged.
 *
 * The result is what the user saw on release:
 * - the row's agents come first, in their dropped order;
 * - every other enabled agent follows, in its previous order;
 * - disabled agents keep the exact positions they had.
 *
 * Putting the row's agents back into the slots they came from would NOT be
 * what the user saw. The selected pill always stays on the row, even when its
 * own slot is past the cut (it then sits last, before the ⋯ button). Say the
 * row is `[A, B, S]` with `C D E` folded away, and A is dropped at the end.
 * Slot-filling would save A into S's old slot, behind C, D and E. A would then
 * drop into the popover the moment the drag ended.
 */
export function mergeRowOrder(
  all: readonly OrderedAgent[],
  row: readonly AgentType[]
): AgentType[] | null {
  const enabled = all.filter((a) => a.enabled).map((a) => a.agent_type)
  const enabledSet = new Set(enabled)
  // Only enabled agents can be on the row. Anything else (an agent disabled
  // elsewhere mid-drag) is dropped rather than resurrected.
  const moved = row.filter((t) => enabledSet.has(t))
  const movedSet = new Set(moved)

  // Same relative order as before → the drag ended where it started. Checked
  // here and not by comparing the merged list: with the selected pill past the
  // cut, the merge alone would already move it ahead of the folded agents.
  const before = enabled.filter((t) => movedSet.has(t))
  if (before.every((t, i) => t === moved[i])) return null

  const nextEnabled = [...moved, ...enabled.filter((t) => !movedSet.has(t))]
  let i = 0
  return all.map((a) => (a.enabled ? nextEnabled[i++] : a.agent_type))
}

// Every agent row writes the one global order, so saves are queued app-wide,
// one at a time and in drop order. The backend writes the order row by row, so
// two saves in flight at once (two drops in quick succession, in this row or in
// another selector) can interleave into a mix of both, or (over a remote
// server) land out of order and store the EARLIER drop while the rows show the
// later one. The queue swallows failures so one failed save can't block the
// rest; each save still reports its own. Nor can one stalled save: the web
// transport stops timing a call once its headers arrive, and the desktop
// `invoke` has no timeout at all, so a save still running
// `SAVE_QUEUE_STALL_MS` after it STARTED is given up on: the queue moves on,
// and the save resolves `"stalled"` so its selector stops waiting on it.
let agentOrderSaveQueue: Promise<unknown> = Promise.resolve()
export const SAVE_QUEUE_STALL_MS = 15_000

export function enqueueAgentOrderSave(
  order: AgentType[]
): Promise<"saved" | "stalled"> {
  const run = agentOrderSaveQueue.then(() => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const stalled = new Promise<"stalled">((resolve) => {
      timer = setTimeout(() => resolve("stalled"), SAVE_QUEUE_STALL_MS)
    })
    const saved = acpReorderAgents(order).then(() => "saved" as const)
    return Promise.race([saved, stalled]).finally(() => clearTimeout(timer))
  })
  agentOrderSaveQueue = run.catch(() => {})
  return run
}
