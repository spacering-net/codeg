// The message list's view of a conversation: its transcript cut into turns,
// with the prompts this client sent and the transcript doesn't hold.
// Reference-stable (see `timelineViewOf`).

import {
  parseAgentInstanceId,
  type Item,
  type TurnSummary,
  type UserBlock,
} from "@/lib/agent-contract"
import type { MessageTurn } from "@/lib/types"
import type {
  ComingSwitch,
  ConversationRuntimeSession,
  OptimisticTurn,
  TimelineTurnView,
} from "@/stores/conversation-runtime/shape"
import {
  runningTurnOf,
  turnOfItem,
  type ClientTranscript,
} from "@/stores/conversation-runtime/transcript"

export const EMPTY_TIMELINE_VIEW: TimelineTurnView[] = []

/** The key prefix of an optimistic prompt's view (and its item's id). */
export const OPTIMISTIC_KEY_PREFIX = "optimistic:"

interface ViewCache {
  transcript: ClientTranscript | null
  optimisticTurns: OptimisticTurn[]
  leftOutPrompts: ConversationRuntimeSession["leftOutPrompts"]
  views: TimelineTurnView[]
  byKey: Map<string, TimelineTurnView>
}

const caches = new Map<number, ViewCache>()

/** Forget the views built for one conversation, or for all (`null`). */
export function clearTimelineViews(conversationId: number | null): void {
  if (conversationId === null) caches.clear()
  else caches.delete(conversationId)
}

/**
 * The turns `session` shows, oldest first: one view per transcript turn
 * (items before the first turn, when there is none to take them, under
 * `pre:<first item id>`), then the prompts still on their way, each with the
 * switch it makes until the transcript shows that. A prompt its turn ended
 * without goes above that turn.
 *
 * Reference-stable: the same array while the transcript and those prompts are
 * the same objects, and the same view object for a turn whose summary, items
 * and liveness are unchanged — so a delta to one turn leaves every other view
 * identical.
 */
export function timelineViewOf(
  session: ConversationRuntimeSession | undefined
): TimelineTurnView[] {
  if (!session) return EMPTY_TIMELINE_VIEW
  const t = session.transcript
  const { optimisticTurns, leftOutPrompts } = session
  const cache = caches.get(session.conversationId)
  if (
    cache &&
    cache.transcript === t &&
    cache.optimisticTurns === optimisticTurns &&
    cache.leftOutPrompts === leftOutPrompts
  ) {
    return cache.views
  }
  const previous = cache?.byKey
  const byKey = new Map<string, TimelineTurnView>()
  const keep = (draft: TimelineTurnView): TimelineTurnView => {
    const known = previous?.get(draft.key)
    const view =
      known &&
      known.turn === draft.turn &&
      known.live === draft.live &&
      known.coming === draft.coming &&
      sameItems(known.items, draft.items)
        ? known
        : draft
    byKey.set(view.key, view)
    return view
  }

  const views: TimelineTurnView[] = t ? turnViewsOf(t).map(keep) : []
  for (const [turnId, prompt] of leftOutPrompts ?? []) {
    const at = views.findIndex((view) => view.key === turnId)
    if (at >= 0 && !hasPrompt(views[at])) {
      views.splice(at, 0, keep(promptViewOf(prompt)))
    }
  }
  if (optimisticTurns.length > 0) {
    const pending = optimisticTurns.map((turn) => {
      const view = promptViewOf(optimisticItemOf(turn))
      const { coming } = turn
      if (coming && !hasSwitch(t, coming)) view.coming = coming
      return keep(view)
    })
    // A turn that started for the prompt before its message arrived: the
    // prompt goes above it.
    const last = views[views.length - 1]
    const awaitsPrompt = last !== undefined && last.live && !hasPrompt(last)
    if (awaitsPrompt) views.splice(views.length - 1, 0, ...pending)
    else views.push(...pending)
  }

  const result =
    views.length === 0
      ? EMPTY_TIMELINE_VIEW
      : cache && sameItems(cache.views, views)
        ? cache.views
        : views
  caches.set(session.conversationId, {
    transcript: t,
    optimisticTurns,
    leftOutPrompts,
    views: result,
    byKey,
  })
  return result
}

/** `t` cut into turns, in turn order; each turn's items in transcript order. */
function turnViewsOf(t: ClientTranscript): TimelineTurnView[] {
  const running = runningTurnOf(t)
  const itemsByTurn = new Map<string, Item[]>()
  const loose: Item[] = []
  const known = new Set(t.turns.map((turn) => turn.turn_id))
  for (const item of t.items) {
    const turnId = turnOfItem(t, item)
    if (turnId === null || !known.has(turnId)) {
      loose.push(item)
      continue
    }
    const list = itemsByTurn.get(turnId)
    if (list) list.push(item)
    else itemsByTurn.set(turnId, [item])
  }
  const views: TimelineTurnView[] = []
  if (loose.length > 0) {
    views.push({
      key: `pre:${loose[0].id}`,
      turn: null,
      items: loose,
      live: false,
    })
  }
  const seen = new Set<string>()
  for (const turn of t.turns) {
    // One view per turn id (a summary is replaced in place, never repeated).
    if (seen.has(turn.turn_id)) continue
    seen.add(turn.turn_id)
    views.push(turnView(turn, itemsByTurn.get(turn.turn_id), running))
  }
  return views
}

function turnView(
  turn: TurnSummary,
  items: Item[] | undefined,
  running: TurnSummary | null
): TimelineTurnView {
  return {
    key: turn.turn_id,
    turn,
    items: items ?? [],
    live: running !== null && running.turn_id === turn.turn_id,
  }
}

/** An optimistic prompt as the `user_message` it will become. Its item keeps
 *  its object for as long as the prompt does. */
const optimisticItems = new WeakMap<MessageTurn, Item>()

export function optimisticItemOf(turn: MessageTurn): Item {
  let item = optimisticItems.get(turn)
  if (!item) {
    const content: UserBlock[] = []
    for (const block of turn.blocks) {
      if (block.type === "text") {
        content.push({ type: "text", text: block.text })
      } else if (block.type === "image") {
        content.push({
          type: "image",
          data: block.data,
          mime_type: block.mime_type,
          ...(block.uri ? { uri: block.uri } : {}),
        })
      }
    }
    item = {
      id: `${OPTIMISTIC_KEY_PREFIX}${turn.id}`,
      type: "user_message",
      source: "prompt",
      content,
      op_id: turn.id,
      status: "pending",
      ...(turn.timestamp ? { at: turn.timestamp } : {}),
    }
    optimisticItems.set(turn, item)
  }
  return item
}

/** A prompt the transcript doesn't hold: in no turn of its own. */
function promptViewOf(item: Item): TimelineTurnView {
  return { key: item.id, turn: null, items: [item], live: false }
}

/** Whether `t` ends in the switch, with no message after it yet. That is any
 *  away from the agent before: the backend may have gone to another source than
 *  was said here, or to another agent, picked while that one was starting. */
function hasSwitch(t: ClientTranscript | null, coming: ComingSwitch): boolean {
  const items = t?.items ?? []
  for (let at = items.length - 1; at >= 0; at--) {
    const item = items[at]
    if (item.type === "segment_boundary") {
      return agentIn(item.to_instance) !== agentIn(coming.from)
    }
    if (item.type === "user_message" && !item.parent_id) return false
  }
  return false
}

function agentIn(source: string): string | null {
  return parseAgentInstanceId(source)?.kind ?? null
}

function hasPrompt(view: TimelineTurnView): boolean {
  return view.items.some((item) => item.type === "user_message")
}

function sameItems<T>(a: readonly T[], b: readonly T[]): boolean {
  return a.length === b.length && a.every((value, i) => value === b[i])
}
