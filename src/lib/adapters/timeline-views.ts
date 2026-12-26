/**
 * A transcript's items cut into per-turn views (`TimelineTurnView`), for a
 * transcript held outside the runtime store — the read-only sub-agent viewer
 * and the tests. The store's own `selectTimelineView` is what the
 * conversation view reads; this follows the same shape: one view per logical
 * turn, keyed by its `turn_id` (or `pre:<first item id>` for items before any
 * turn), holding every item of the turn, children included, in transcript
 * order.
 */

import type { Item, ItemId, TurnSummary } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"

/**
 * The views of `items`. `running` says the session is at work: its last turn
 * that has not ended (`stop_reason` absent) is then the live one.
 */
export function timelineViewsOf(
  items: readonly Item[],
  turns: readonly TurnSummary[],
  running: boolean
): TimelineTurnView[] {
  const summaries = new Map<string, TurnSummary>()
  for (const turn of turns) summaries.set(turn.turn_id, turn)

  const views: TimelineTurnView[] = []
  const byKey = new Map<string, TimelineTurnView>()
  const keyOfItem = new Map<ItemId, string>()
  let lastKey: string | null = null
  let lastWasTurnless = false

  for (const item of items) {
    let key: string
    if (item.turn_id) {
      key = item.turn_id
    } else if (item.parent_id && keyOfItem.has(item.parent_id)) {
      key = keyOfItem.get(item.parent_id)!
    } else if (lastWasTurnless && lastKey !== null) {
      key = lastKey
    } else {
      key = `pre:${item.id}`
    }
    keyOfItem.set(item.id, key)
    lastWasTurnless = !item.turn_id && !item.parent_id
    lastKey = key

    let view = byKey.get(key)
    if (!view) {
      view = {
        key,
        turn: item.turn_id ? (summaries.get(item.turn_id) ?? null) : null,
        items: [],
        live: false,
      }
      byKey.set(key, view)
      views.push(view)
    }
    view.items.push(item)
  }

  if (running) {
    for (let i = views.length - 1; i >= 0; i -= 1) {
      const view = views[i]!
      if (!view.turn) continue
      if (view.turn.stop_reason === undefined) view.live = true
      break
    }
  }
  return views
}
