"use client"

/**
 * The conversations stopped because what they ran on can't be used: all of
 * them, for the marks in the lists, and those on screen with what they could
 * go on with. Read again whenever the backend says one changed, wherever it
 * was answered.
 */

import { useEffect } from "react"
import { create } from "zustand"

import {
  parseAgentInstanceId,
  type ConversationStop,
  type StopAnswered,
  type StopPhase,
} from "@/lib/agent-contract"
import {
  answerStop,
  getConversationStop,
  listConversationStops,
  type AnswerStopInput,
} from "@/lib/api/conversation-stop"
import {
  CONVERSATION_STOP_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
  type SourcesChangedPayload,
} from "@/lib/api/sources"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { UnsubscribeFn } from "@/lib/transport/types"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"

type ById<T> = Readonly<Record<number, T>>

interface ConversationStopsStore {
  /** Every stopped conversation, by id, without its offers. */
  listed: ById<ConversationStop>
  /** `listed` is what the backend said, not the empty start. */
  read: boolean
  /** Of the conversations on screen, those that are stopped, with them. */
  open: ById<ConversationStop>
}

export const useConversationStopsStore = create<ConversationStopsStore>(() => ({
  listed: {},
  read: false,
  open: {},
}))

// Requests are numbered as they are sent, and an answer never replaces a newer
// one of the same conversation.
let issued = 0
/** Answers to requests before this one are another backend's. */
let first = 0
const applied = new Map<number, number>()
/** The last request of each conversation that isn't answered yet. */
const reading = new Map<number, number>()

function put(conversationId: number, stop: ConversationStop | null): void {
  useConversationStopsStore.setState((state) => {
    if (stop) return { open: { ...state.open, [conversationId]: stop } }
    if (!(conversationId in state.open)) return state
    const open = { ...state.open }
    delete open[conversationId]
    return { open }
  })
}

async function readOne(conversationId: number): Promise<void> {
  issued += 1
  const request = issued
  reading.set(conversationId, request)
  try {
    const stop = await getConversationStop(conversationId)
    if (request < Math.max(first, applied.get(conversationId) ?? 0)) return
    applied.set(conversationId, request)
    put(conversationId, stop)
  } catch (error) {
    // What is shown stays, and the next change reads again.
    console.warn("[ConversationStops] read:", error)
  } finally {
    if (reading.get(conversationId) === request) reading.delete(conversationId)
  }
}

let listing = false
let listAgain = false

/** One read at a time: several conversations stop at once when they share
 *  what ran out, and each of them says so. */
async function readList(): Promise<void> {
  if (listing) {
    listAgain = true
    return
  }
  listing = true
  do {
    listAgain = false
    const since = first
    try {
      const stops = await listConversationStops()
      if (since === first) {
        useConversationStopsStore.setState({
          listed: Object.fromEntries(
            stops.map((stop) => [stop.conversation_id, stop])
          ),
          read: true,
        })
      }
    } catch (error) {
      console.warn("[ConversationStops] list:", error)
    }
  } while (listAgain)
  listing = false
}

/** The conversations on screen, and by how many surfaces. */
const shown = new Map<number, number>()
let listReaders = 0
let disposers: Array<() => void> = []

function listen<T>(event: string, handler: (payload: T) => void): void {
  let unsubscribe: UnsubscribeFn | null = null
  let disposed = false
  try {
    void subscribe<T>(event, handler).then(
      (dispose) => {
        if (disposed) dispose()
        else unsubscribe = dispose
      },
      () => {}
    )
  } catch {
    // No transport to subscribe through: mounts still read.
  }
  disposers.push(() => {
    disposed = true
    unsubscribe?.()
  })
}

function startListening(): void {
  listen<{ conversation_id: number }>(
    CONVERSATION_STOP_CHANGED_EVENT,
    ({ conversation_id }) => {
      if (listReaders > 0) void readList()
      if (shown.has(conversation_id)) void readOne(conversation_id)
      // Off screen: read when it is back, and not shown as it was meanwhile.
      else put(conversation_id, null)
    }
  )
  // Added, turned on, usable again, or its models known at last: a stopped one
  // may go on there. What is being read now may be from before that.
  listen<SourcesChangedPayload>(SOURCES_CHANGED_EVENT, ({ kind }) => {
    const { open } = useConversationStopsStore.getState()
    for (const id of shown.keys()) {
      const stop = open[id]
      if (
        stop
          ? parseAgentInstanceId(stop.instance)?.kind === kind
          : reading.has(id)
      ) {
        void readOne(id)
      }
    }
  })
  try {
    const offReconnect = onTransportReconnect(() => {
      if (listReaders > 0) void readList()
      for (const id of shown.keys()) void readOne(id)
    })
    if (offReconnect) disposers.push(offReconnect)
  } catch {
    // No transport yet: nothing to reconnect.
  }
}

function stopListening(): void {
  const running = disposers
  disposers = []
  for (const dispose of running) dispose()
}

function isRead(): boolean {
  return listReaders > 0 || shown.size > 0
}

function show(conversationId: number): () => void {
  if (!isRead()) startListening()
  const by = shown.get(conversationId) ?? 0
  shown.set(conversationId, by + 1)
  // Never a store write inside the effect that mounts the first reader.
  if (by === 0) queueMicrotask(() => void readOne(conversationId))
  return () => {
    const left = (shown.get(conversationId) ?? 1) - 1
    if (left > 0) {
      shown.set(conversationId, left)
      return
    }
    // Already out: a test's reset took it.
    if (shown.delete(conversationId) && !isRead()) stopListening()
  }
}

function showList(): () => void {
  if (!isRead()) startListening()
  listReaders += 1
  if (listReaders === 1) queueMicrotask(() => void readList())
  return () => {
    if (listReaders === 0) return
    listReaders -= 1
    if (!isRead()) stopListening()
  }
}

/** Why the conversation is stopped and what it could go on with, kept current
 *  while mounted; `null` when it isn't stopped, and until it is read. */
export function useConversationStop(
  conversationId: number | null
): ConversationStop | null {
  useEffect(
    () => (conversationId === null ? undefined : show(conversationId)),
    [conversationId]
  )
  return useConversationStopsStore((state) =>
    conversationId === null ? null : (state.open[conversationId] ?? null)
  )
}

/** Every stopped conversation by its id, without its offers. For a surface
 *  that marks a whole list: subscribe once and hand each row its own. */
export function useStoppedConversations(): ById<ConversationStop> {
  useEffect(() => showList(), [])
  return useConversationStopsStore((state) => state.listed)
}

/** Tells `onAsk` of each stop that begins to ask while mounted; not of those
 *  that did before. Keep it stable between renders. */
export function useNewlyAsking(onAsk: (stop: ConversationStop) => void): void {
  useEffect(() => {
    const unsubscribe = useConversationStopsStore.subscribe((now, before) => {
      if (now.listed === before.listed || !before.read) return
      for (const stop of Object.values(now.listed)) {
        if (stop.phase !== "asking") continue
        const last = before.listed[stop.conversation_id]
        const asked =
          last?.phase === "asking" && last.attempt_id === stop.attempt_id
        if (!asked) onAsk(stop)
      }
    })
    const release = showList()
    return () => {
      unsubscribe()
      release()
    }
  }, [onAsk])
}

/** When a stopped conversation goes on by itself; `null` for any other, and
 *  while it looks whether it can. */
export function waitsUntil(stop: ConversationStop | undefined): string | null {
  return stop?.phase === "waiting" ? (stop.until ?? null) : null
}

/** Whether one conversation is stopped, for a single mark: re-renders only
 *  when that changes. */
export function useStopPhase(conversationId: number | null): StopPhase | null {
  useEffect(
    () => (conversationId === null ? undefined : showList()),
    [conversationId]
  )
  return useConversationStopsStore((state) =>
    conversationId === null
      ? null
      : (state.listed[conversationId]?.phase ?? null)
  )
}

/** Answers a stop: the outcomes, the asked one's first. What came of it has
 *  been read by then, so that the card never asks again meanwhile. */
export async function answerConversationStop(
  input: AnswerStopInput
): Promise<StopAnswered[]> {
  try {
    return await answerStop(input)
  } finally {
    await readOne(input.conversationId)
  }
}

function reset(): void {
  issued += 1
  first = issued
  applied.clear()
  reading.clear()
  useConversationStopsStore.setState({ listed: {}, read: false, open: {} })
}

registerBackendScopedStoreReset(reset)

/** Test-only: a cold store and no listeners. */
export function resetConversationStopsForTest(): void {
  stopListening()
  shown.clear()
  listReaders = 0
  listing = false
  listAgain = false
  reset()
}
