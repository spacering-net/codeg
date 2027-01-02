// Takes a conversation's transcript to one of its messages: finds where the
// message stands in the transcript that is shown, pages the history in down to
// it, and once the thread draws its row (`useConversationJump`) scrolls there
// and highlights it for a while.

import type { StickToBottomContext } from "use-stick-to-bottom"
import type { ItemId } from "@/lib/agent-contract"
import {
  locateConversationMatch,
  type ConversationPlace,
} from "@/lib/api/conversation-search"
import { isNotFoundError, toErrorMessage } from "@/lib/app-error"
import {
  useConversationJumpStore,
  type JumpTarget,
} from "@/stores/conversation-jump-store"
import { getRuntimeSession } from "@/stores/conversation-runtime/selectors"
import type {
  ConversationRuntimeSession,
  TimelineTurnView,
} from "@/stores/conversation-runtime/shape"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"
import type { ClientTranscript } from "@/stores/conversation-runtime/transcript"

/** How long a row is highlighted: `JumpHighlight` fades within it. */
export const JUMP_HIGHLIGHT_MS = 2000

/** How often a message is looked for while the transcript it was found in is
 *  replaced: by the connection's as the agent comes up, or by a fresh copy
 *  after a page of it could not be read. */
const MAX_TRIES = 4

/** How long the view has to stay where it landed for the landing to be over:
 *  the rows around it are measured, and moved by it, as they are drawn. Frames
 *  count too, for a page too busy to draw. */
const LANDING_MS = 300
const LANDING_FRAMES = 5

/** What a reader moves the thread with. */
const READER_INPUT = ["wheel", "touchmove", "pointerdown", "keydown"] as const

/** A row of the thread; one that draws a message has its `group`. */
export interface JumpRow {
  key: string
  /** Named by the first item it draws. */
  group?: { id: ItemId }
}

/**
 * The row that draws item `itemId`, or null when the thread doesn't have the
 * item (any more). A reply is one row, named by its first item, however many
 * items and turns it is made of. Rows stand in the order of `timeline`, so the
 * item's is the last one that doesn't start after it.
 */
export function rowOfItem(
  timeline: readonly TimelineTurnView[],
  rows: readonly JumpRow[],
  itemId: ItemId
): { index: number; key: string } | null {
  const order = new Map<ItemId, number>()
  for (const view of timeline) {
    for (const item of view.items) {
      if (item.status !== "retracted") order.set(item.id, order.size)
    }
  }
  const at = order.get(itemId)
  if (at === undefined) return null
  let found: { index: number; key: string } | null = null
  for (let index = 0; index < rows.length; index += 1) {
    const { group, key } = rows[index]!
    const start = group && order.get(group.id)
    if (start === undefined) continue
    if (start > at) break
    found = { index, key }
  }
  return found
}

/** Where the view lands: of its bottom lock, and what it scrolls in. */
export type JumpThread = Pick<
  StickToBottomContext,
  "scrollRef" | "state" | "stopScroll"
>

/** Brings the row a jump lands on into its place in the view, by what is
 *  measured so far; true when it was there. */
export type AlignRow = () => boolean

type ArrivalAnswer = "landed" | "gone" | "replaced"

/** A message whose turn is loaded: what is left is for the view to do. */
export interface JumpArrival {
  itemId: ItemId
  /** The transcript it was found in (`ClientTranscript.loaded`). */
  loaded: object
  answer: (answer: ArrivalAnswer) => void
}

/** Why a jump came to nothing: the message is not in the conversation any
 *  more, or it could not be found or loaded, which can be tried again. */
export type JumpMiss = "gone" | "failed"

interface JumpState {
  arrival: JumpArrival | null
  /** The row that is highlighted, by its key. */
  highlightedKey: string | null
}

const IDLE: JumpState = { arrival: null, highlightedKey: null }

/**
 * What `read` finds in the conversation's session, as soon as it finds
 * something (anything but undefined); null when `signal` ends the wait.
 */
function untilSession<T>(
  conversationId: number,
  read: (session: ConversationRuntimeSession | null) => T | undefined,
  signal: AbortSignal
): Promise<T | null> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve(null)
      return
    }
    const end = (value: T | null) => {
      unsubscribe()
      signal.removeEventListener("abort", stop)
      resolve(value)
    }
    const stop = () => end(null)
    const look = () => {
      const found = read(getRuntimeSession(conversationId))
      if (found !== undefined) end(found)
    }
    const unsubscribe = useConversationRuntimeStore.subscribe(look)
    signal.addEventListener("abort", stop)
    look()
  })
}

/** The transcript the conversation shows, once it has one. Null when it could
 *  not be loaded, which the view says in its place, or on `signal`. */
function shownTranscript(
  conversationId: number,
  signal: AbortSignal
): Promise<ClientTranscript | null> {
  return untilSession(
    conversationId,
    (session) =>
      session?.transcript ?? (session?.transcriptError ? null : undefined),
    signal
  )
}

async function placeOf(
  conversationId: number,
  target: JumpTarget,
  connectionId: string | null
): Promise<ConversationPlace | null> {
  if ("place" in target) return target.place
  const rowId =
    getRuntimeSession(conversationId)?.dbConversationId ?? conversationId
  return locateConversationMatch(rowId, target.matchId, connectionId)
}

/** Aborted once the reader moves the thread, or with `over`. */
function whileReaderStays(
  thread: JumpThread | null,
  over: AbortSignal
): AbortSignal {
  const moved = new AbortController()
  const leave = () => moved.abort()
  const port = thread?.scrollRef.current
  for (const type of READER_INPUT) {
    port?.addEventListener(type, leave, { passive: true })
  }
  over.addEventListener("abort", leave)
  moved.signal.addEventListener("abort", () => {
    for (const type of READER_INPUT) port?.removeEventListener(type, leave)
    over.removeEventListener("abort", leave)
  })
  return moved.signal
}

/**
 * Holds the row in its place until it stays there: the rows above it are drawn
 * for the first time, higher or lower than was thought. Over with the first
 * press or key wherever it goes, as to send a message or to get to the end.
 *
 * And the jump's own scroll is taken for the reader's: one down to a message
 * near the end gets the thread to follow the end again, and a reply coming in
 * would carry the message off.
 */
function hold(
  align: AlignRow,
  thread: JumpThread | null,
  stays: AbortSignal
): void {
  const over = new AbortController()
  const { signal } = over
  const end = () => over.abort()
  stays.addEventListener("abort", end, { signal })
  for (const type of ["pointerdown", "keydown"]) {
    document.addEventListener(type, end, { capture: true, signal })
  }
  const giveUp = performance.now() + JUMP_HIGHLIGHT_MS
  let since = performance.now()
  let frames = 0
  const check = () => {
    const now = performance.now()
    if (now >= giveUp) end()
    if (signal.aborted) return
    if (thread?.state.isAtBottom) thread.stopScroll()
    frames += 1
    if (!align()) {
      since = now
      frames = 0
    }
    if (now - since >= LANDING_MS && frames >= LANDING_FRAMES) end()
    else requestAnimationFrame(check)
  }
  requestAnimationFrame(check)
}

/**
 * The jumps of one transcript view. One at a time: a new one takes the place
 * of the last, and nothing that was still out for that one counts any more.
 */
export class ConversationJumper {
  private state = IDLE
  private readonly listeners = new Set<() => void>()
  /** Ends the last jump, with everything still to come of it. */
  private over: AbortController | null = null
  /** Whether the reader is still where the last jump landed; null while it is
   *  on its way. */
  private stays: AbortSignal | null = null
  /** The row the last jump has highlighted. */
  private seenKey: string | null = null
  private thread: JumpThread | null = null
  private fading: ReturnType<typeof setTimeout> | undefined

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  readonly read = (): JumpState => this.state

  /**
   * Take the view to `target`. `tell` hears when that comes to nothing, with
   * the signal of the jump: what it shows stands until then. It hears nothing
   * of a conversation that can't be opened, which the view says itself.
   *
   * Returns what gives this jump up while it is on its way. One that landed
   * stays as it is.
   */
  begin(
    conversationId: number,
    target: JumpTarget,
    tell: (miss: JumpMiss, over: AbortSignal) => void
  ): () => void {
    this.drop()
    const over = new AbortController()
    this.over = over
    // One asked for in another conversation takes the place of this one too.
    over.signal.addEventListener(
      "abort",
      useConversationJumpStore.subscribe(({ jump }) => {
        if (jump) this.drop()
      })
    )
    void this.run(conversationId, target, tell, over.signal)
    return () => {
      if (this.over === over && this.stays === null) this.drop()
    }
  }

  /** Give up the last jump: what it waits for and what it still shows. */
  drop(): void {
    this.over?.abort()
    this.over = null
    this.stays = null
    this.seenKey = null
    this.thread = null
    clearTimeout(this.fading)
    this.set(IDLE)
  }

  /** The view has the row of `arrival`, `key`: go there. */
  land(
    arrival: JumpArrival,
    key: string,
    align: AlignRow,
    thread: JumpThread | null
  ): void {
    if (!this.over || this.state.arrival !== arrival) return
    // Off the end first, wherever the message is from here: a conversation
    // just opened is still being scrolled to its end, and one with a reply
    // coming in follows it.
    thread?.stopScroll()
    align()
    const stays = whileReaderStays(thread, this.over.signal)
    hold(align, thread, stays)
    // Highlighted once: brought back to the row, the reader knows it.
    if (this.seenKey !== key) this.highlight(key)
    this.seenKey = key
    this.stays = stays
    this.thread = thread
    arrival.answer("landed")
  }

  private async run(
    conversationId: number,
    target: JumpTarget,
    tell: (miss: JumpMiss, over: AbortSignal) => void,
    signal: AbortSignal
  ): Promise<void> {
    const shown = () => getRuntimeSession(conversationId)?.transcript?.loaded
    const from = shown()
    let end = await this.seek(conversationId, target, signal)
    while (end === "landed" && (await this.losesPlace(conversationId))) {
      this.stays = null
      end = await this.seek(conversationId, target, signal)
    }
    // A place is one in the transcript it was found in. That another doesn't
    // have it there says nothing about the message.
    if (end === "gone" && "place" in target && shown() !== from) return
    if (end === "gone" || end === "failed") tell(end, signal)
  }

  /** Bring the message into the loaded turns, and the view to it; null when
   *  the jump is over before. */
  private async seek(
    conversationId: number,
    target: JumpTarget,
    signal: AbortSignal
  ): Promise<"landed" | JumpMiss | null> {
    const { loadOlderTurnsThrough, loadTranscript } =
      useConversationRuntimeStore.getState().actions
    for (let tries = 0; tries < MAX_TRIES; tries += 1) {
      const transcript = await shownTranscript(conversationId, signal)
      if (!transcript) return null
      const { connectionId, loaded } = transcript
      // Its places are not those of the one shown now.
      const replaced = () =>
        getRuntimeSession(conversationId)?.transcript?.loaded !== loaded

      let place: ConversationPlace | null
      try {
        place = await placeOf(conversationId, target, connectionId)
      } catch (error) {
        if (signal.aborted) return null
        if (replaced()) continue
        if (connectionId !== null && isNotFoundError(error)) {
          // The connection has ended, and what was said on it is still shown:
          // the history takes its place.
          await loadTranscript(conversationId)
          if (signal.aborted) return null
          if (replaced()) continue
        }
        console.warn("[ConversationJump] locate:", toErrorMessage(error))
        return "failed"
      }
      if (signal.aborted) return null
      if (replaced()) continue
      if (!place) return "gone"

      const reached = await loadOlderTurnsThrough(
        conversationId,
        place.turn_index
      )
      if (signal.aborted) return null
      if (replaced()) continue
      if (!reached) return "failed"

      const answer = await this.arrive(place.item_id, loaded, signal)
      if (answer !== "replaced") return answer
    }
    return "failed"
  }

  /** Hand the message to the view, and wait for what it says. */
  private arrive(
    itemId: ItemId,
    loaded: object,
    signal: AbortSignal
  ): Promise<ArrivalAnswer | null> {
    return new Promise((resolve) => {
      const arrival: JumpArrival = {
        itemId,
        loaded,
        answer: (answer) => {
          if (this.state.arrival !== arrival) return
          this.set({ ...this.state, arrival: null })
          resolve(answer)
        },
      }
      signal.addEventListener("abort", () => resolve(null))
      this.set({ ...this.state, arrival })
    })
  }

  /**
   * Whether the message the jump landed at is taken from under its reader.
   * A conversation opens on its history while the agent comes up, and the
   * connection's transcript then takes the place of that one: with its latest
   * turns alone, where the two don't line up. Resolves once that happened, or
   * can't any more.
   */
  private async losesPlace(conversationId: number): Promise<boolean> {
    const { stays, thread } = this
    const landedIn = getRuntimeSession(conversationId)?.transcript
    if (!stays || landedIn?.connectionId !== null) return false
    const next = await untilSession(
      conversationId,
      (session) =>
        session?.transcript && session.transcript.loaded !== landedIn.loaded
          ? session.transcript
          : undefined,
      stays
    )
    // Back at the end: the way down was pressed.
    return next !== null && !thread?.state.isAtBottom
  }

  private highlight(key: string): void {
    clearTimeout(this.fading)
    this.fading = setTimeout(
      () => this.set({ ...this.state, highlightedKey: null }),
      JUMP_HIGHLIGHT_MS
    )
    this.set({ ...this.state, highlightedKey: key })
  }

  private set(state: JumpState): void {
    if (state === this.state) return
    this.state = state
    for (const listener of this.listeners) listener()
  }
}
