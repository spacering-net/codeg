"use client"

/**
 * Which source the conversations on screen run on, what is picked for their
 * next message, and why one can't go on where it is: read once per
 * conversation however many surfaces show it, and again whenever the backend
 * says it changed, wherever that was done.
 */

import { useEffect } from "react"
import { create } from "zustand"

import {
  parseAgentInstanceId,
  type ConversationSettings,
  type ConversationSource,
} from "@/lib/agent-contract"
import {
  getConversationSource,
  setConversationStays,
  switchSource,
  type SwitchSourceInput,
} from "@/lib/api/conversation-source"
import {
  CONVERSATION_SOURCE_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
  type SourcesChangedPayload,
} from "@/lib/api/sources"
import { rememberConversationSettings } from "@/lib/known-conversation-settings"
import { onTransportReconnect, subscribe } from "@/lib/platform"
import type { UnsubscribeFn } from "@/lib/transport/types"

import { registerBackendScopedStoreReset } from "./backend-scoped-store-reset"
import { settleSourceRefusal } from "./source-refusals-store"

interface ConversationSourceStore {
  /** By conversation id; absent until read. */
  sources: Readonly<Record<number, ConversationSource>>
}

export const useConversationSourceStore = create<ConversationSourceStore>(
  () => ({ sources: {} })
)

// Requests are numbered as they are sent, and an answer never replaces a newer
// one of the same conversation.
let issued = 0
/** Answers to requests before this one are another backend's. */
let first = 0
const applied = new Map<number, number>()

function apply(request: number, source: ConversationSource): void {
  const id = source.conversation_id
  if (request < Math.max(first, applied.get(id) ?? 0)) return
  applied.set(id, request)
  if (source.settings) rememberConversationSettings(id, source.settings)
  useConversationSourceStore.setState((state) => ({
    sources: { ...state.sources, [id]: source },
  }))
}

/** Reads it again. A failure keeps what there is. */
export async function refreshConversationSource(
  conversationId: number
): Promise<void> {
  issued += 1
  const request = issued
  try {
    apply(request, await getConversationSource(conversationId))
  } catch (error) {
    // The row still names its source, and the next change reads again.
    console.warn("[ConversationSource] read:", error)
  }
}

/** The conversations shown, and by how many surfaces. */
const shown = new Map<number, number>()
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
    CONVERSATION_SOURCE_CHANGED_EVENT,
    ({ conversation_id }) => {
      if (shown.has(conversation_id)) {
        void refreshConversationSource(conversation_id)
      }
    }
  )
  // One turned off, removed or back again: whether a conversation can go on
  // where it is depends on it.
  listen<SourcesChangedPayload>(SOURCES_CHANGED_EVENT, ({ kind }) => {
    const { sources } = useConversationSourceStore.getState()
    for (const id of shown.keys()) {
      const held = sources[id]
      const of = held && parseAgentInstanceId(held.instance)?.kind
      if (!of || of === kind) void refreshConversationSource(id)
    }
  })
  try {
    const offReconnect = onTransportReconnect(() => {
      for (const id of shown.keys()) void refreshConversationSource(id)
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

function show(conversationId: number): () => void {
  if (shown.size === 0) startListening()
  const by = shown.get(conversationId) ?? 0
  shown.set(conversationId, by + 1)
  // Never a store write inside the effect that mounts the first reader.
  if (by === 0) {
    queueMicrotask(() => void refreshConversationSource(conversationId))
  }
  return () => {
    const left = (shown.get(conversationId) ?? 1) - 1
    if (left > 0) {
      shown.set(conversationId, left)
      return
    }
    // Already out: a test's reset took it.
    if (shown.delete(conversationId) && shown.size === 0) stopListening()
  }
}

/** What the conversation runs on, kept current while mounted; `null` for a
 *  draft, and until it is read. */
export function useConversationSource(
  conversationId: number | null
): ConversationSource | null {
  useEffect(
    () => (conversationId === null ? undefined : show(conversationId)),
    [conversationId]
  )
  return useConversationSourceStore((state) =>
    conversationId === null ? null : (state.sources[conversationId] ?? null)
  )
}

/** Goes on with another source, at once or with the next message; rejects
 *  when it couldn't, and the conversation is where it was. */
export async function switchConversationSource(
  input: SwitchSourceInput
): Promise<ConversationSource> {
  issued += 1
  const request = issued
  const source = await switchSource(input)
  apply(request, source)
  settleSourceRefusal(input.conversationId)
  return source
}

/** "Don't switch this conversation automatically": shown at once, and taken
 *  back when it couldn't be stored. */
export async function changeConversationStays(
  conversationId: number,
  stays: boolean
): Promise<void> {
  const put = (value: boolean) =>
    useConversationSourceStore.setState((state) => {
      const held = state.sources[conversationId]
      if (!held) return state
      return {
        sources: {
          ...state.sources,
          [conversationId]: { ...held, stays: value },
        },
      }
    })
  put(stays)
  try {
    await setConversationStays(conversationId, stays)
  } catch (error) {
    put(!stays)
    throw error
  }
}

function sameSettings(
  a: ConversationSettings | undefined,
  b: ConversationSettings
): boolean {
  if (!a || a.mode !== b.mode || a.next_mode !== b.next_mode) return false
  const [was, is] = [a.options ?? {}, b.options ?? {}]
  const ids = Object.keys(is)
  return (
    ids.length === Object.keys(was).length &&
    ids.every((id) => was[id] === is[id])
  )
}

/** What its session is set to now, as the backend records on its row too: so
 *  that the conversation is shown on it again when it is next opened. */
export function noteConversationSettings(
  conversationId: number,
  settings: ConversationSettings
): void {
  rememberConversationSettings(conversationId, settings)
  useConversationSourceStore.setState((state) => {
    const held = state.sources[conversationId]
    if (!held || sameSettings(held.settings, settings)) return state
    return {
      sources: { ...state.sources, [conversationId]: { ...held, settings } },
    }
  })
}

function reset(): void {
  issued += 1
  first = issued
  applied.clear()
  useConversationSourceStore.setState({ sources: {} })
}

registerBackendScopedStoreReset(reset)

/** Test-only: a cold store and no listeners. */
export function resetConversationSourcesForTest(): void {
  stopListening()
  shown.clear()
  reset()
}
