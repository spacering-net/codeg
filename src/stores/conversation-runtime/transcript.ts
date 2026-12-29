// The client transcript: a conversation's `TranscriptSnapshot` with the live
// `AgentEvent`s applied on top. A rule-for-rule mirror of the Rust reducer
// (`codeg-acp/src/acp/session_state/transcript.rs`, the only reducer), so the
// client and a snapshot cut after the same events agree. Pure: every function
// returns a new transcript sharing whatever it did not change (an untouched
// item keeps its object, an untouched list keeps its array), or the very same
// transcript when nothing changed; the timeline adapter memoizes on that.

import { carriesHandoff } from "@/lib/adapters/relay-messages"
import {
  type AgentEvent,
  type AgentInstanceId,
  type AgentRequest,
  type AnswerOrigin,
  type Item,
  type ItemId,
  type ItemStatus,
  type MoveMethod,
  type OlderCursor,
  type RequestAnswer,
  type RequestId,
  type SessionPatch,
  type SessionView,
  type TextChannel,
  type ToolApproval,
  type TranscriptPage,
  type TranscriptSnapshot,
  type TurnId,
  type TurnSummary,
  opensSegment,
  parseAgentInstanceId,
} from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import type { ConversationRuntimeSession } from "@/stores/conversation-runtime/shape"

export interface ClientTranscript {
  /** The live connection it follows; `null` for a history transcript. */
  connectionId: string | null
  /** The snapshot this was loaded from: the same object through every event
   *  and page applied to it, another after a reload. While it is the same,
   *  the turns above `older` are the ones the snapshot was cut from. */
  loaded: object
  /** The `seq` of the snapshot, or of the last event that changed it. */
  seq: number
  /** What happened after it to items of the pages put in since the snapshot
   *  may be missing here, or be in twice: a page isn't cut at `seq`.
   *  `Infinity` without such a page. */
  pagedSeq: number
  /** Oldest first: the loaded window and any pages prepended to it. */
  turns: TurnSummary[]
  /** Transcript order. A replaced item is a new object; the rest keep theirs. */
  items: Item[]
  index: ReadonlyMap<ItemId, number>
  /** Tool calls whose bulky payload the server left out; expand by id. */
  trimmed: ReadonlySet<ItemId>
  /** A delta didn't line up with the item's text; refetch the item. */
  resync: ReadonlySet<ItemId>
  /** Oldest first. */
  openRequests: AgentRequest[]
  session: SessionView
  older: OlderCursor | null
  /**
   * Bookkeeping the Rust reducer keeps per item and the wire doesn't carry:
   * the turn each item counts with (its `turn_id`, else the turn that was the
   * latest when it arrived; absent before the first turn), and the change
   * counters that decide a rebind merge. A snapshot or a page starts them
   * from what it shows (see `membershipOf`).
   */
  membership: ReadonlyMap<ItemId, TurnId>
  revs: ReadonlyMap<ItemId, ItemRevs>
  /** The counter when each open request opened (the newest owns a call's
   *  approval). */
  requestRevs: ReadonlyMap<RequestId, number>
  rev: number
}

/** Rust `Entry::rev` / `Entry::approval_rev`. */
export interface ItemRevs {
  /** At the item's last content change (approvals aside). */
  rev: number
  /** When the approval it carries was opened or upserted. */
  approvalRev: number
}

const NO_REVS: ItemRevs = { rev: 0, approvalRev: 0 }

// ─── Snapshots and pages ────────────────────────────────────────────────

/** A transcript loaded from `s`; `connectionId` null for a history one. */
export function transcriptFromSnapshot(
  s: TranscriptSnapshot,
  connectionId: string | null
): ClientTranscript {
  const items = s.items ?? []
  const turns = s.turns ?? []
  const openRequests = s.open_requests ?? []
  const requestRevs = new Map<RequestId, number>()
  openRequests.forEach((request, i) =>
    requestRevs.set(request.request_id, i + 1)
  )
  return {
    connectionId,
    loaded: {},
    seq: s.seq,
    pagedSeq: Infinity,
    turns,
    items,
    index: indexOf(items),
    trimmed: new Set(s.trimmed ?? []),
    resync: new Set(),
    openRequests,
    session: s.session,
    older: s.older ?? null,
    membership: membershipOf(items, turns),
    revs: approvalRevsOf(items, requestRevs, new Map()),
    requestRevs,
    rev: openRequests.length,
  }
}

/**
 * `revs` with the approval revision of each of `items` that carries an
 * approval and has none recorded: its request's revision while that request
 * is open, else 1 — older than anything this client applies afterwards, but
 * newer than a call that has no approval at all. A loaded window starts with
 * no history of its own, and without this a rebind merge onto such a call
 * (provisional `p` with an approval → durable `d` without one) would drop the
 * approval.
 */
function approvalRevsOf(
  items: readonly Item[],
  requestRevs: ReadonlyMap<RequestId, number>,
  revs: ReadonlyMap<ItemId, ItemRevs>
): ReadonlyMap<ItemId, ItemRevs> {
  let next: Map<ItemId, ItemRevs> | null = null
  for (const item of items) {
    const approval = toolApprovalOf(item)
    if (approval === undefined || revs.has(item.id)) continue
    next ??= new Map(revs)
    next.set(item.id, {
      rev: 0,
      approvalRev: requestRevs.get(approval.request_id) ?? 1,
    })
  }
  return next ?? revs
}

/** `t` with the older page `p` in front of it. Turns and items it already
 *  holds are not added twice. */
export function prependPage(
  t: ClientTranscript,
  p: TranscriptPage
): ClientTranscript {
  const knownTurns = new Set(t.turns.map((turn) => turn.turn_id))
  const pageTurns = (p.turns ?? []).filter(
    (turn) => !knownTurns.has(turn.turn_id)
  )
  const pageItems = (p.items ?? []).filter((item) => !t.index.has(item.id))
  const older = p.older ?? null
  if (pageTurns.length === 0 && pageItems.length === 0) {
    return sameCursor(t.older, older) ? t : { ...t, older }
  }
  const items = [...pageItems, ...t.items]
  const membership = new Map(membershipOf(pageItems, pageTurns))
  for (const [id, turn] of t.membership) membership.set(id, turn)
  const trimmed = new Set(t.trimmed)
  for (const id of p.trimmed ?? []) trimmed.add(id)
  return {
    ...t,
    pagedSeq: Math.min(t.pagedSeq, t.seq, p.seq),
    turns: [...pageTurns, ...t.turns],
    items,
    index: indexOf(items),
    trimmed,
    membership,
    revs: approvalRevsOf(pageItems, t.requestRevs, t.revs),
    older,
  }
}

/**
 * `t`, read from somewhere else than `shown` (the agent came up, or its
 * connection ended), with the turns `shown` has above it in front: who reads
 * there keeps the place. Just `t` where the two don't line up, or where one of
 * those items isn't final.
 */
export function keepOlderTurns(
  t: ClientTranscript,
  shown: ClientTranscript | null
): ClientTranscript {
  const first = t.items[0]
  // Read again from where it was, it replaces all there is.
  if (!first || !t.older || !shown || shown.connectionId === t.connectionId) {
    return t
  }
  const above = t.older.before - (shown.older?.before ?? 0)
  const at = shown.index.get(first.id)
  if (above <= 0 || at === undefined) return t
  // By the item, as a turn the agent ran has another id in its history.
  if (shown.turns[above]?.turn_id !== turnOfItem(shown, shown.items[at])) {
    return t
  }
  const turns = shown.turns.slice(0, above)
  const kept = new Set<TurnId | null>(turns.map((turn) => turn.turn_id))
  const items = shown.items.filter((item) => kept.has(turnOfItem(shown, item)))
  if (items.some((item) => isOpen(item) || shown.resync.has(item.id))) return t
  return prependPage(t, {
    seq: t.seq,
    turns,
    items,
    trimmed: items.map(({ id }) => id).filter((id) => shown.trimmed.has(id)),
    // Good there too, as a connection starts with the history; one that isn't
    // reads as stale, and the transcript is loaded again.
    older: shown.older ?? undefined,
  })
}

/**
 * `t` with what changed since it was as `answer` was asked for (its `changes`
 * say how that fits in): the window a whole snapshot from where `t` starts
 * would have given, but with every item that didn't change the same object.
 * `null` where the two don't fit, and only a whole snapshot helps.
 */
export function mergeChanges(
  t: ClientTranscript,
  answer: TranscriptSnapshot
): ClientTranscript | null {
  const { changes } = answer
  if (!changes || !sameCursor(t.older, answer.older ?? null)) return null
  const changed = answer.items ?? []
  const at = changes.at ?? []
  const left = new Set<ItemId>(changes.removed)
  for (const item of changed) left.add(item.id)
  const kept = t.items.filter((item) => !left.has(item.id))
  if (
    at.length !== changed.length ||
    kept.length + changed.length !== changes.items
  ) {
    return null
  }
  const items: Item[] = []
  let next = 0
  while (items.length < changes.items) {
    const item =
      at[next] === items.length ? changed[next++] : kept[items.length - next]
    // A place that isn't one.
    if (item === undefined) return null
    items.push(item)
  }
  const turns = [...t.turns]
  for (const turn of answer.turns ?? []) {
    const index = turns.findIndex((known) => known.turn_id === turn.turn_id)
    if (index >= 0) turns[index] = turn
    else turns.push(turn)
  }
  if (turns.length !== changes.turns) return null
  const trimmed = [...t.trimmed].filter((id) => !left.has(id))
  trimmed.push(...(answer.trimmed ?? []))
  const merged = transcriptFromSnapshot(
    { ...answer, turns, items, trimmed },
    t.connectionId
  )
  // The turns above it are the same ones still.
  return { ...merged, loaded: t.loaded }
}

/** `t` with each of `whole` in its place (expanded or resynced items): no
 *  longer trimmed, no longer out of step. */
export function replaceItems(
  t: ClientTranscript,
  whole: readonly Item[]
): ClientTranscript {
  const items = [...t.items]
  const trimmed = new Set(t.trimmed)
  const resync = new Set(t.resync)
  let replaced = false
  for (const item of whole) {
    const pos = t.index.get(item.id)
    if (pos === undefined) continue
    replaced = true
    items[pos] = item
    trimmed.delete(item.id)
    resync.delete(item.id)
  }
  return replaced ? { ...t, items, trimmed, resync } : t
}

/**
 * The turn each item of a window counts with: the turn it names
 * (`item.turn_id`); for an item that names none, the turn of the item before
 * it, and for the untagged items before any such one the window's first turn
 * (the Rust reducer's "the latest turn when it arrived").
 */
function membershipOf(
  items: readonly Item[],
  turns: readonly TurnSummary[]
): Map<ItemId, TurnId> {
  const membership = new Map<ItemId, TurnId>()
  let current: TurnId | undefined = turns[0]?.turn_id
  for (const item of items) {
    if (item.turn_id !== undefined) current = item.turn_id
    if (current !== undefined) membership.set(item.id, current)
  }
  return membership
}

// ─── Events ─────────────────────────────────────────────────────────────

/** `t` with `e`, published at `seq`, applied; `t` itself when it changes
 *  nothing. `now` stamps a settled approval (the Rust reducer's clock). */
export function applyAgentEvent(
  t: ClientTranscript,
  e: AgentEvent,
  seq: number,
  now: string = new Date().toISOString()
): ClientTranscript {
  return applyAgentEvents(t, [{ seq, event: e }], now)
}

/** `t` with every event of `batch` applied in order, copying what changes
 *  once for the whole batch. */
export function applyAgentEvents(
  t: ClientTranscript,
  batch: readonly { seq: number; event: AgentEvent }[],
  now: string = new Date().toISOString()
): ClientTranscript {
  if (batch.length === 0) return t
  const d = new Draft(t, now)
  for (const { seq, event } of batch) {
    const before = d.changes
    applyOne(d, event)
    if (d.changes !== before) d.seq = seq
  }
  return d.finish()
}

function applyOne(d: Draft, e: AgentEvent): void {
  switch (e.type) {
    case "item.upsert":
      return upsert(d, e.item)
    case "item.append_text":
      return appendText(d, e.item_id, e.channel, e.from, e.text)
    case "item.append_output":
      return appendOutput(d, e.item_id, e.text, e.replace === true)
    case "item.close":
      return close(d, e.item_id, e.status)
    case "item.rebind":
      return rebind(d, e.from, e.to)
    case "turn.started":
      return turnStarted(d, summaryOf(e.turn_id, e.attempt, e.origin))
    case "turn.completed": {
      const summary = summaryOf(e.turn_id, e.attempt, e.origin)
      summary.stop_reason = e.stop_reason
      if (e.failure) summary.failure = e.failure
      return turnCompleted(d, summary)
    }
    case "session.patch":
      return patchSession(d, e.patch)
    case "thread.reset":
      return reset(d)
    case "thread.truncate":
      return truncate(d, e.item_id)
    case "request.open":
      return openRequest(d, e.request)
    case "request.resolved":
      return settleRequest(d, e.request_id, {
        answer: e.answer,
        origin: e.origin,
      })
    case "request.withdrawn":
      return settleRequest(d, e.request_id, null)
    default:
      // `unknown`, and any event type this build doesn't know.
      return
  }
}

/** A turn summary as the Rust side serializes it: `origin` left out when it
 *  is `prompt`. */
function summaryOf(
  turnId: TurnId,
  attempt: number,
  origin: TurnSummary["origin"]
): TurnSummary {
  const summary: TurnSummary = { turn_id: turnId, attempt }
  if (origin !== undefined && origin !== "prompt") summary.origin = origin
  return summary
}

function upsert(d: Draft, item: Item): void {
  if (item.status === "retracted") return retract(d, item.id)
  const namedTurn =
    item.turn_id !== undefined && d.turnIndex(item.turn_id) >= 0
      ? item.turn_id
      : undefined
  const pos = d.index.get(item.id)
  if (pos !== undefined) {
    const existing = d.items[pos]
    const carries = toolApprovalOf(item) !== undefined
    // No approval on the upsert: the projected one stays.
    const projected = toolApprovalOf(existing)
    const next =
      item.type === "tool_call" && !carries && projected !== undefined
        ? { ...item, approval: projected }
        : item
    const unchanged =
      sameJson(existing, next) &&
      !d.resync.has(item.id) &&
      !d.trimmed.has(item.id) &&
      (namedTurn === undefined || d.membership.get(item.id) === namedTurn)
    if (unchanged) return
    const rev = d.nextRev()
    const revs = d.revs.get(item.id) ?? NO_REVS
    d.setRevs(item.id, {
      rev,
      approvalRev: carries ? rev : revs.approvalRev,
    })
    d.setItem(pos, next)
    if (namedTurn !== undefined) d.setMembership(item.id, namedTurn)
    d.unflag(item.id)
    projectOpenApproval(d, pos)
    return
  }
  const rev = d.nextRev()
  const turn = namedTurn ?? d.turns[d.turns.length - 1]?.turn_id
  const newPos = d.pushItem(item)
  if (turn !== undefined) d.setMembership(item.id, turn)
  d.setRevs(item.id, {
    rev,
    approvalRev: toolApprovalOf(item) !== undefined ? rev : 0,
  })
  projectOpenApproval(d, newPos)
}

function appendText(
  d: Draft,
  id: ItemId,
  channel: TextChannel,
  from: number,
  text: string
): void {
  const pos = d.index.get(id)
  if (pos === undefined) return
  // Out of step: only the next upsert brings the item back.
  if (d.resync.has(id)) return
  const rev = d.nextRev()
  const item = d.items[pos]
  let next: Item | null = null
  if (
    channel === "text" &&
    (item.type === "assistant_text" ||
      item.type === "reasoning" ||
      item.type === "plan")
  ) {
    const length = channelBytes(item, "text", item.text)
    if (length === from) {
      next = { ...item, text: item.text + text }
      rememberBytes(next, "text", length + utf8Bytes(text))
    }
  } else if (channel === "input" && item.type === "tool_call") {
    const current = item.input_streaming ?? ""
    const length = channelBytes(item, "input", current)
    if (length === from) {
      next = { ...item, input_streaming: current + text }
      rememberBytes(next, "input", length + utf8Bytes(text))
    }
  }
  if (next === null) {
    d.flagResync(id)
    return
  }
  d.setRevs(id, { ...(d.revs.get(id) ?? NO_REVS), rev })
  if (text.length > 0) d.setItem(pos, next)
}

function appendOutput(
  d: Draft,
  id: ItemId,
  text: string,
  replace: boolean
): void {
  const pos = d.index.get(id)
  if (pos === undefined) return
  const rev = d.nextRev()
  const item = d.items[pos]
  if (item.type !== "tool_call") return
  const output = replace ? text : (item.output ?? "") + text
  if (output === item.output) return
  d.setItem(pos, { ...item, output })
  d.setRevs(id, { ...(d.revs.get(id) ?? NO_REVS), rev })
}

function close(d: Draft, id: ItemId, status: ItemStatus): void {
  if (status === "retracted") return retract(d, id)
  const pos = d.index.get(id)
  if (pos === undefined) return
  const rev = d.nextRev()
  const item = d.items[pos]
  if (item.status === status) return
  d.setItem(pos, { ...item, status })
  d.setRevs(id, { ...(d.revs.get(id) ?? NO_REVS), rev })
}

/**
 * Remove `id` and everything that depends on it: items nested under it
 * (`parent_id`, recursively), the subagent a removed tool call started
 * (`subagent_ref`) and background tasks a removed tool call started. Starts
 * from the id whether or not the item itself is here.
 */
function retract(d: Draft, id: ItemId): void {
  const gone = new Set<ItemId>([id])
  for (;;) {
    const known = gone.size
    for (const item of d.items) {
      if (gone.has(item.id)) {
        if (item.type === "tool_call" && item.subagent_ref !== undefined) {
          gone.add(item.subagent_ref)
        }
        continue
      }
      const nested = item.parent_id !== undefined && gone.has(item.parent_id)
      const started =
        item.type === "background_task" &&
        item.tool_call !== undefined &&
        gone.has(item.tool_call)
      if (nested || started) gone.add(item.id)
    }
    if (gone.size === known) break
  }
  if (!d.items.some((item) => gone.has(item.id))) return
  d.replaceItems(d.items.filter((item) => !gone.has(item.id)))
  for (const goneId of gone) d.forget(goneId)
}

/**
 * Move `from`'s id, and every reference to it, to `to`. When `to` is there
 * already the two merge: the content changed last wins, at the earlier of
 * the two places; the approval of the newest request naming either comes
 * along.
 */
function rebind(d: Draft, from: ItemId, to: ItemId): void {
  if (from === to) return
  const fromPos = d.index.get(from)
  if (fromPos === undefined) return
  const toPos = d.index.get(to)
  if (toPos === undefined) {
    d.setItem(fromPos, { ...d.items[fromPos], id: to })
    d.moveIndex(from, to, fromPos)
    d.moveKeys(from, to)
  } else {
    const fromRevs = d.revs.get(from) ?? NO_REVS
    const toRevs = d.revs.get(to) ?? NO_REVS
    const fromLater = fromRevs.rev > toRevs.rev
    const later = fromLater ? d.items[fromPos] : d.items[toPos]
    const other = fromLater ? d.items[toPos] : d.items[fromPos]
    const laterRevs = fromLater ? fromRevs : toRevs
    const otherRevs = fromLater ? toRevs : fromRevs
    let merged: Item = { ...later, id: to }
    let mergedRevs = laterRevs
    const otherApproval = toolApprovalOf(other)
    // The newer approval wins; with none on the content winner, the other
    // side's stays (Rust `carry_approval`).
    if (
      otherApproval !== undefined &&
      merged.type === "tool_call" &&
      (otherRevs.approvalRev > laterRevs.approvalRev ||
        toolApprovalOf(later) === undefined)
    ) {
      merged = { ...merged, approval: otherApproval }
      mergedRevs = { ...laterRevs, approvalRev: otherRevs.approvalRev }
    }
    const laterId = fromLater ? from : to
    const membership = d.membership.get(laterId)
    const resync = d.resync.has(laterId)
    const trimmed = d.trimmed.has(laterId)
    const items = [...d.items]
    items[Math.min(fromPos, toPos)] = merged
    items.splice(Math.max(fromPos, toPos), 1)
    d.replaceItems(items)
    d.forget(from)
    d.forget(to)
    d.setRevs(to, mergedRevs)
    if (membership !== undefined) d.setMembership(to, membership)
    if (resync) d.flagResync(to)
    if (trimmed) d.flagTrimmed(to)
  }
  d.items.forEach((item, pos) => {
    let next = item
    if (next.parent_id === from) next = { ...next, parent_id: to }
    if (next.type === "tool_call" && next.subagent_ref === from) {
      next = { ...next, subagent_ref: to }
    }
    if (next.type === "background_task" && next.tool_call === from) {
      next = { ...next, tool_call: to }
    }
    if (next !== item) d.setItem(pos, next)
  })
  d.openRequests.forEach((request, pos) => {
    if (request.item_id === from) {
      d.setRequest(pos, { ...request, item_id: to })
    }
  })
}

/** Whether a rebind of `from` to `to` merges two items `t` can't tell the
 *  newer of: it was loaded with both as they are. */
export function isRebindUnsure(
  t: ClientTranscript,
  from: ItemId,
  to: ItemId
): boolean {
  return (
    from !== to &&
    [from, to].every((id) => t.index.has(id) && !t.revs.get(id)?.rev)
  )
}

/** Add a turn. Items that named it before it was known now count with it,
 *  and the first turn takes every item before it that names no turn. */
function addTurn(d: Draft, summary: TurnSummary): void {
  const first = d.turns.length === 0
  for (const item of d.items) {
    const named = item.turn_id === summary.turn_id
    const beforeAny =
      first && item.turn_id === undefined && !d.membership.has(item.id)
    if (named || beforeAny) d.setMembership(item.id, summary.turn_id)
  }
  d.setTurns([...d.turns, summary])
}

function turnStarted(d: Draft, summary: TurnSummary): void {
  const index = d.turnIndex(summary.turn_id)
  // A new attempt reopens the turn.
  if (index >= 0) return replaceTurn(d, index, summary)
  addTurn(d, summary)
}

/** Record how the turn ended and close its items still open: `cancelled`
 *  after a cancel or a superseded turn, else `completed`. Work that outlives
 *  its turn keeps its status. */
function turnCompleted(d: Draft, summary: TurnSummary): void {
  const turnId = summary.turn_id
  const closed: ItemStatus =
    summary.stop_reason === "cancelled" || summary.stop_reason === "superseded"
      ? "cancelled"
      : "completed"
  const index = d.turnIndex(turnId)
  if (index >= 0) replaceTurn(d, index, summary)
  else addTurn(d, summary)
  const rev = d.nextRev()
  d.items.forEach((item, pos) => {
    const ofTurn =
      item.turn_id !== undefined
        ? item.turn_id === turnId
        : d.membership.get(item.id) === turnId
    if (!ofTurn || !isOpen(item) || outlivesTurn(item)) return
    d.setItem(pos, { ...item, status: closed })
    d.setRevs(item.id, { ...(d.revs.get(item.id) ?? NO_REVS), rev })
  })
}

function replaceTurn(d: Draft, index: number, summary: TurnSummary): void {
  if (sameJson(d.turns[index], summary)) return
  const turns = [...d.turns]
  turns[index] = summary
  d.setTurns(turns)
}

function isOpen(item: Item): boolean {
  return item.status === "pending" || item.status === "in_progress"
}

/** Work a turn's end leaves running: its producer closes it. */
function outlivesTurn(item: Item): boolean {
  return (
    item.type === "background_task" ||
    item.type === "delegation" ||
    item.type === "subagent"
  )
}

/** Apply a patch: an absent field leaves the value, `null` clears a
 *  clearable one, a cleared or false field is left out (as on the wire). */
function patchSession(d: Draft, patch: SessionPatch): void {
  const view: Record<string, unknown> = { ...d.session }
  for (const [key, value] of Object.entries(patch)) {
    if (value === undefined) continue
    if (value === null || value === false) delete view[key]
    else view[key] = value
  }
  if (sameJson(view, d.session)) return
  d.setSession(view as SessionView)
}

function reset(d: Draft): void {
  if (d.items.length === 0 && d.turns.length === 0 && d.older === null) return
  d.replaceItems([])
  d.setTurns([])
  d.clearKeys()
  d.setOlder(null)
}

/**
 * Drop `id` and every item after it, then reconcile the turns with what
 * survives: a turn keeps its summary while any of its items is left, a turn
 * whose items all went is dropped, and a turn that never had items stays
 * only if it isn't after the cut item's turn.
 */
function truncate(d: Draft, id: ItemId): void {
  const pos = d.index.get(id)
  if (pos === undefined) return
  const cutTurn = d.membership.get(id)
  const cutIndex = cutTurn === undefined ? -1 : d.turnIndex(cutTurn)
  const had = itemsPerTurn(d, d.items)
  const kept = d.items.slice(0, pos)
  const has = itemsPerTurn(d, kept)
  for (const item of d.items.slice(pos)) d.forget(item.id)
  d.replaceItems(kept)
  const turns = d.turns.filter((turn, index) => {
    if ((has.get(turn.turn_id) ?? 0) > 0) return true
    const before = had.get(turn.turn_id) ?? 0
    return before === 0 && cutIndex >= 0 && index <= cutIndex
  })
  if (turns.length !== d.turns.length) d.setTurns(turns)
}

/** How many of `items` count with each turn; an item with no turn counts
 *  with the first. */
function itemsPerTurn(d: Draft, items: readonly Item[]): Map<TurnId, number> {
  const first = d.turns[0]?.turn_id
  const counts = new Map<TurnId, number>()
  for (const item of items) {
    const turn = d.membership.get(item.id) ?? first
    if (turn !== undefined) counts.set(turn, (counts.get(turn) ?? 0) + 1)
  }
  return counts
}

function openRequest(d: Draft, request: AgentRequest): void {
  const pos = d.openRequests.findIndex(
    (open) => open.request_id === request.request_id
  )
  if (pos >= 0) {
    if (!sameJson(d.openRequests[pos], request)) d.setRequest(pos, request)
  } else {
    d.setRequests([...d.openRequests, request])
  }
  const rev = d.nextRev()
  d.setRequestRev(request.request_id, rev)
  const target = approvalTarget(d, request)
  if (target === undefined) return
  const item = d.items[target]
  if (item.type !== "tool_call") return
  const approval: ToolApproval = { request_id: request.request_id }
  if (!sameJson(item.approval, approval)) {
    d.setItem(target, { ...item, approval })
  }
  d.setRevs(item.id, {
    ...(d.revs.get(item.id) ?? NO_REVS),
    approvalRev: rev,
  })
}

/** Remove an open request (`resolution` null for a withdrawal) and record on
 *  the tool call it owns the approval of how it ended. */
function settleRequest(
  d: Draft,
  requestId: RequestId,
  resolution: { answer: RequestAnswer; origin?: AnswerOrigin } | null
): void {
  const pos = d.openRequests.findIndex((open) => open.request_id === requestId)
  if (pos < 0) return
  const request = d.openRequests[pos]
  d.setRequests(d.openRequests.filter((_, i) => i !== pos))
  d.deleteRequestRev(requestId)
  const target = approvalTarget(d, request)
  if (target === undefined) return
  const item = d.items[target]
  // Only the approval this request owns: a late answer to an older request
  // never overwrites a newer one. Not a content change.
  if (item.type !== "tool_call" || item.approval?.request_id !== requestId) {
    return
  }
  const approval: ToolApproval = { ...item.approval, at: d.now }
  if (resolution) {
    if (resolution.origin !== undefined) approval.origin = resolution.origin
    else delete approval.origin
    const answer = resolution.answer
    if (answer.type === "option") {
      const chosen =
        request.type === "approval"
          ? request.options.find(
              (option) => option.option_id === answer.option_id
            )
          : undefined
      approval.option_id = answer.option_id
      if (chosen) approval.label = chosen.label
      else delete approval.label
      if (chosen?.intent) approval.intent = chosen.intent
      else delete approval.intent
    }
  }
  d.setItem(target, { ...item, approval })
}

function isToolApproval(request: AgentRequest): boolean {
  return request.type === "approval" && request.subject === "tool"
}

/** Where the tool call `request` asks to approve stands, when it is a tool
 *  approval of a call this transcript holds. */
function approvalTarget(d: Draft, request: AgentRequest): number | undefined {
  if (!isToolApproval(request) || request.item_id === undefined) return
  const pos = d.index.get(request.item_id)
  if (pos === undefined || d.items[pos].type !== "tool_call") return
  return pos
}

/** Give the tool call at `pos`, when it has no approval, the newest open tool
 *  approval naming it. */
function projectOpenApproval(d: Draft, pos: number): void {
  const item = d.items[pos]
  if (item.type !== "tool_call" || item.approval !== undefined) return
  let newest: { requestId: RequestId; rev: number } | null = null
  for (const request of d.openRequests) {
    if (!isToolApproval(request) || request.item_id !== item.id) continue
    const rev = d.requestRevs.get(request.request_id) ?? 0
    if (newest === null || rev > newest.rev) {
      newest = { requestId: request.request_id, rev }
    }
  }
  if (newest === null) return
  d.setItem(pos, { ...item, approval: { request_id: newest.requestId } })
  d.setRevs(item.id, {
    ...(d.revs.get(item.id) ?? NO_REVS),
    approvalRev: newest.rev,
  })
}

function toolApprovalOf(item: Item): ToolApproval | undefined {
  return item.type === "tool_call" ? item.approval : undefined
}

// ─── The draft: copy-on-write state for one batch ───────────────────────

class Draft {
  seq: number
  rev: number
  older: OlderCursor | null
  session: SessionView
  /** Bumped by every write; a batch that never bumps it changed nothing. */
  changes = 0
  /** A boundary, or the place of one, may have changed. */
  private restarted = false
  turns: TurnSummary[]
  items: Item[]
  index: ReadonlyMap<ItemId, number>
  trimmed: ReadonlySet<ItemId>
  resync: ReadonlySet<ItemId>
  openRequests: AgentRequest[]
  membership: ReadonlyMap<ItemId, TurnId>
  revs: ReadonlyMap<ItemId, ItemRevs>
  requestRevs: ReadonlyMap<RequestId, number>
  private owned = new Set<string>()

  constructor(
    private readonly base: ClientTranscript,
    readonly now: string
  ) {
    this.seq = base.seq
    this.rev = base.rev
    this.older = base.older
    this.session = base.session
    this.turns = base.turns
    this.items = base.items
    this.index = base.index
    this.trimmed = base.trimmed
    this.resync = base.resync
    this.openRequests = base.openRequests
    this.membership = base.membership
    this.revs = base.revs
    this.requestRevs = base.requestRevs
  }

  finish(): ClientTranscript {
    if (this.changes === 0) return this.base
    const starts = this.restarted ? null : sessionStarts.get(this.base.items)
    if (starts) sessionStarts.set(this.items, starts)
    return {
      connectionId: this.base.connectionId,
      loaded: this.base.loaded,
      seq: this.seq,
      pagedSeq: this.base.pagedSeq,
      turns: this.turns,
      items: this.items,
      index: this.index,
      trimmed: this.trimmed,
      resync: this.resync,
      openRequests: this.openRequests,
      session: this.session,
      older: this.older,
      membership: this.membership,
      revs: this.revs,
      requestRevs: this.requestRevs,
      rev: this.rev,
    }
  }

  nextRev(): number {
    this.rev += 1
    return this.rev
  }

  /** Where the turn `turnId` stands (the latest with that id), or -1. */
  turnIndex(turnId: TurnId): number {
    for (let i = this.turns.length - 1; i >= 0; i--) {
      if (this.turns[i].turn_id === turnId) return i
    }
    return -1
  }

  private own<T>(name: string, value: T, copy: (value: T) => T): T {
    if (this.owned.has(name)) return value
    this.owned.add(name)
    return copy(value)
  }

  private mutableItems(): Item[] {
    this.items = this.own("items", this.items, (items) => [...items])
    return this.items
  }

  private mutableIndex(): Map<ItemId, number> {
    this.index = this.own("index", this.index, (index) => new Map(index))
    return this.index as Map<ItemId, number>
  }

  private mutableSet(name: "trimmed" | "resync"): Set<ItemId> {
    this[name] = this.own(name, this[name], (set) => new Set(set))
    return this[name] as Set<ItemId>
  }

  private mutableMembership(): Map<ItemId, TurnId> {
    this.membership = this.own(
      "membership",
      this.membership,
      (map) => new Map(map)
    )
    return this.membership as Map<ItemId, TurnId>
  }

  private mutableRevs(): Map<ItemId, ItemRevs> {
    this.revs = this.own("revs", this.revs, (map) => new Map(map))
    return this.revs as Map<ItemId, ItemRevs>
  }

  private mutableRequestRevs(): Map<RequestId, number> {
    this.requestRevs = this.own(
      "requestRevs",
      this.requestRevs,
      (map) => new Map(map)
    )
    return this.requestRevs as Map<RequestId, number>
  }

  setItem(pos: number, item: Item): void {
    const before = this.items[pos]
    if (before === item) return
    if (isBoundary(before) || isBoundary(item)) this.restarted = true
    this.mutableItems()[pos] = item
    this.changes += 1
  }

  pushItem(item: Item): number {
    const pos = this.items.length
    if (isBoundary(item)) this.restarted = true
    this.mutableItems().push(item)
    this.mutableIndex().set(item.id, pos)
    this.changes += 1
    return pos
  }

  /** A new item list (removals, a merge): reindexed from scratch. */
  replaceItems(items: Item[]): void {
    this.items = items
    this.restarted = true
    this.owned.add("items")
    this.index = indexOf(items)
    this.owned.add("index")
    this.changes += 1
  }

  moveIndex(from: ItemId, to: ItemId, pos: number): void {
    const index = this.mutableIndex()
    index.delete(from)
    index.set(to, pos)
    this.changes += 1
  }

  /** Move `from`'s bookkeeping to `to`. */
  moveKeys(from: ItemId, to: ItemId): void {
    const membership = this.membership.get(from)
    const revs = this.revs.get(from)
    const resync = this.resync.has(from)
    const trimmed = this.trimmed.has(from)
    this.forget(from)
    if (membership !== undefined) this.setMembership(to, membership)
    if (revs !== undefined) this.setRevs(to, revs)
    if (resync) this.flagResync(to)
    if (trimmed) this.flagTrimmed(to)
  }

  /** Drop every piece of bookkeeping kept for `id`. */
  forget(id: ItemId): void {
    if (this.membership.has(id)) this.mutableMembership().delete(id)
    if (this.revs.has(id)) this.mutableRevs().delete(id)
    this.unflag(id)
  }

  clearKeys(): void {
    this.membership = new Map()
    this.revs = new Map()
    this.trimmed = new Set()
    this.resync = new Set()
    for (const name of ["membership", "revs", "trimmed", "resync"]) {
      this.owned.add(name)
    }
    this.changes += 1
  }

  setMembership(id: ItemId, turn: TurnId): void {
    if (this.membership.get(id) === turn) return
    this.mutableMembership().set(id, turn)
    this.changes += 1
  }

  setRevs(id: ItemId, revs: ItemRevs): void {
    this.mutableRevs().set(id, revs)
  }

  flagResync(id: ItemId): void {
    if (this.resync.has(id)) return
    this.mutableSet("resync").add(id)
    this.changes += 1
  }

  flagTrimmed(id: ItemId): void {
    if (this.trimmed.has(id)) return
    this.mutableSet("trimmed").add(id)
    this.changes += 1
  }

  /** No longer out of step, no longer trimmed (an upsert brought it whole). */
  unflag(id: ItemId): void {
    if (this.resync.has(id)) {
      this.mutableSet("resync").delete(id)
      this.changes += 1
    }
    if (this.trimmed.has(id)) {
      this.mutableSet("trimmed").delete(id)
      this.changes += 1
    }
  }

  setTurns(turns: TurnSummary[]): void {
    this.turns = turns
    this.changes += 1
  }

  setRequest(pos: number, request: AgentRequest): void {
    this.openRequests = this.own("openRequests", this.openRequests, (list) => [
      ...list,
    ])
    this.openRequests[pos] = request
    this.changes += 1
  }

  setRequests(requests: AgentRequest[]): void {
    this.openRequests = requests
    this.owned.add("openRequests")
    this.changes += 1
  }

  setRequestRev(id: RequestId, rev: number): void {
    this.mutableRequestRevs().set(id, rev)
  }

  deleteRequestRev(id: RequestId): void {
    if (this.requestRevs.has(id)) this.mutableRequestRevs().delete(id)
  }

  setSession(session: SessionView): void {
    this.session = session
    this.changes += 1
  }

  setOlder(older: OlderCursor | null): void {
    if (this.older === older) return
    this.older = older
    this.changes += 1
  }
}

// ─── Helpers ────────────────────────────────────────────────────────────

function indexOf(items: readonly Item[]): Map<ItemId, number> {
  const index = new Map<ItemId, number>()
  items.forEach((item, pos) => index.set(item.id, pos))
  return index
}

function sameCursor(a: OlderCursor | null, b: OlderCursor | null): boolean {
  if (a === null || b === null) return a === b
  return a.before === b.before && a.prefix_hash === b.prefix_hash
}

/** Structural equality of two JSON values (key order aside). */
export function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (typeof a !== "object" || typeof b !== "object" || !a || !b) return false
  if (Array.isArray(a) !== Array.isArray(b)) return false
  if (Array.isArray(a)) {
    const other = b as unknown[]
    return (
      a.length === other.length &&
      a.every((value, i) => sameJson(value, other[i]))
    )
  }
  const left = a as Record<string, unknown>
  const right = b as Record<string, unknown>
  const keys = Object.keys(left).filter((key) => left[key] !== undefined)
  const otherKeys = Object.keys(right).filter((key) => right[key] !== undefined)
  return (
    keys.length === otherKeys.length &&
    keys.every((key) => sameJson(left[key], right[key]))
  )
}

const encoder = new TextEncoder()

/** The length of `text` in UTF-8 bytes, as Rust's `String::len` counts. */
export function utf8Bytes(text: string): number {
  return text.length === 0 ? 0 : encoder.encode(text).length
}

/**
 * Each item's channel lengths in UTF-8 bytes, kept on the item object an
 * append produced, so the next delta of a streaming item checks its `from`
 * without encoding the whole text again (O(delta) per append).
 */
const byteLengths = new WeakMap<Item, Partial<Record<TextChannel, number>>>()

function channelBytes(item: Item, channel: TextChannel, value: string): number {
  const cached = byteLengths.get(item)?.[channel]
  if (cached !== undefined) return cached
  const length = utf8Bytes(value)
  rememberBytes(item, channel, length)
  return length
}

function rememberBytes(item: Item, channel: TextChannel, length: number): void {
  byteLengths.set(item, { ...byteLengths.get(item), [channel]: length })
}

/** The turn `item` counts with in `t`: the one it names, else the one its
 *  place gives it; the first turn for one with neither, `null` when there is
 *  no turn at all. */
export function turnOfItem(t: ClientTranscript, item: Item): TurnId | null {
  return (
    item.turn_id ?? t.membership.get(item.id) ?? t.turns[0]?.turn_id ?? null
  )
}

/** The session's running turn: the latest, while it has no stop reason. */
export function runningTurnOf(t: ClientTranscript): TurnSummary | null {
  const last = t.turns[t.turns.length - 1]
  return last && last.stop_reason === undefined ? last : null
}

/** Where a new agent session starts in a transcript: at its boundary. */
export interface SessionStart {
  at: number
  from: AgentInstanceId
  to: AgentInstanceId
  method: MoveMethod
}

/** What tells one agent session of a transcript from the next. */
export interface TranscriptSessions {
  starts: readonly SessionStart[]
  index: ReadonlyMap<ItemId, number>
  /** The source of the current one. */
  instance: SessionView["instance"]
}

/** Kept by the list they are in. A changed list takes them over while they
 *  still hold (`Draft.finish`): who shows them has nothing new to draw as a
 *  reply comes in. */
const sessionStarts = new WeakMap<readonly Item[], readonly SessionStart[]>()

function isBoundary(
  item: Item
): item is Extract<Item, { type: "segment_boundary" }> {
  return item.type === "segment_boundary"
}

export function sessionStartsOf(
  items: readonly Item[]
): readonly SessionStart[] {
  let starts = sessionStarts.get(items)
  if (!starts) {
    starts = items.flatMap((item, at) => {
      if (!isBoundary(item) || !opensSegment(item.method)) return []
      const { from_instance: from, to_instance: to, method } = item
      return [{ at, from, to, method }]
    })
    sessionStarts.set(items, starts)
  }
  return starts
}

export function sessionsOf(t: ClientTranscript): TranscriptSessions {
  return {
    starts: sessionStartsOf(t.items),
    index: t.index,
    instance: t.session.instance,
  }
}

/** The source the native session `itemId` is in was left on; `null` for the
 *  session's own current one. Only a switch that starts a new session leaves
 *  one behind: the others take it along, its sub-agents' sessions included. */
export function accountLeftWith(
  { starts, index }: TranscriptSessions,
  itemId: ItemId
): AgentInstanceId | null {
  const place = index.get(itemId)
  if (place === undefined) return null
  return starts.find(({ at }) => at > place)?.from ?? null
}

function kindOf(source: AgentInstanceId): AgentType | null {
  return parseAgentInstanceId(source)?.kind ?? null
}

/** The agent whose session `itemId` is in, which needn't be the one the
 *  conversation is on now; `null` while that isn't known. A boundary counts
 *  with what comes after it. */
export function agentOf(
  sessions: TranscriptSessions,
  itemId: ItemId
): AgentType | null {
  const source = accountLeftWith(sessions, itemId) ?? sessions.instance
  return source ? kindOf(source) : null
}

/** The latest step of a goal in the session the agent on `connectionId` is in
 *  now: the one whose card controls it. The goals of earlier sessions are none
 *  it knows, nor are those of a transcript kept from another connection. */
export function currentGoalStep(
  transcript: ClientTranscript | null | undefined,
  connectionId: string
): ItemId | null {
  if (!transcript || transcript.connectionId !== connectionId) return null
  const { items } = transcript
  const start = sessionStartsOf(items).slice(-1)[0]?.at ?? -1
  for (let at = items.length - 1; at > start; at--) {
    const item = items[at]
    if (item.type !== "tool_call" || item.canonical !== "goal") continue
    // The agent only looking at its goal is no step of it.
    if (!item.parent_id && !item.name.endsWith("get_goal")) return item.id
  }
  return null
}

/** Whether one agent took over from another at a place that is loaded. */
export function hadSeveralAgents(items: readonly Item[]): boolean {
  return sessionStartsOf(items).some(
    ({ from, to }) => kindOf(from) !== kindOf(to)
  )
}

/** Whether a conversation is known to have had several agents. Its transcript
 *  can be loaded from after the last one took over, and its detail from
 *  before. */
export function knowsSeveralAgents({
  severalAgents,
  detail,
  transcript,
}: Pick<
  ConversationRuntimeSession,
  "severalAgents" | "detail" | "transcript"
>): boolean {
  if (severalAgents || detail?.turn_agents) return true
  if (!transcript) return false
  if (hadSeveralAgents(transcript.items)) return true
  const { instance } = transcript.session
  const now = instance ? kindOf(instance) : null
  const before = detail?.summary?.agent_type
  return now !== null && before !== undefined && now !== before
}

/** An item of a session the conversation didn't begin in: a segment's label
 *  (`segment_label` in the backend) names the move that opened it. */
const AFTER_A_MOVE = /^s[1-9]/

/**
 * The last place of a transcript the agent can't be taken back to, neither to
 * edit a message nor to fork; -1 when there is none. That is all of an earlier
 * session and, in the current one, everything up to the message that told the
 * agent about it: without that one it would know nothing of what came before.
 *
 * It is the first of a new session, whichever way the agent was told. In one
 * that was gone back to, messages typed in a terminal can come before it: there
 * it is the one that carries the handoff in the agent's own history, and live,
 * where it doesn't, the first that Codeg sent. Until it is there, all of that
 * session may still come before it.
 */
export function lastOutOfReach({
  items,
  older,
}: Pick<ClientTranscript, "items" | "older">): number {
  const start = sessionStartsOf(items).slice(-1)[0]
  let first = -1
  let sent = -1
  for (let at = items.length - 1; at > (start?.at ?? -1); at--) {
    const item = items[at]
    if (item.type !== "user_message") continue
    if (carriesHandoff(item.content)) return at
    first = at
    if (item.op_id !== undefined) sent = at
  }
  if (start) {
    if (start.method !== "resume_with_handoff") return Math.max(first, start.at)
    return sent < 0 ? items.length - 1 : sent
  }
  // The session began before what is loaded, and its message may be the first
  // that is.
  const cut = older !== null && first >= 0 && AFTER_A_MOVE.test(items[first].id)
  return cut && sent === first ? first : -1
}
