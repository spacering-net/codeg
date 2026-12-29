import { vi } from "vitest"
import type {
  ConversationSearchHit,
  ConversationSearchMatch,
  ConversationSearchStatus,
} from "@/lib/api/conversation-search"
import type { Transport } from "@/lib/transport"
import type { DbConversationSummary } from "@/lib/types"

export function conversationRow(
  id: number,
  more: Partial<DbConversationSummary> = {}
): DbConversationSummary {
  return {
    id,
    folder_id: 1,
    title: `Conversation ${id}`,
    title_locked: false,
    agent_type: "codex",
    status: "completed",
    kind: "regular",
    model: null,
    git_branch: null,
    external_id: null,
    message_count: 2,
    child_count: 0,
    created_at: "2026-12-01T10:00:00Z",
    updated_at: "2026-12-02T10:00:00Z",
    pinned_at: null,
    ...more,
  }
}

/** A conversation found by its title. */
export function titleHit(
  id: number,
  more: Partial<DbConversationSummary> = {}
): ConversationSearchHit {
  return {
    conversation: conversationRow(id, more),
    title_matched: true,
    best: null,
    matches: 0,
  }
}

/** A conversation found by what is said in it. */
export function messageHit(
  id: number,
  best: Partial<ConversationSearchMatch> = {},
  more: Partial<DbConversationSummary> = {}
): ConversationSearchHit {
  return {
    conversation: conversationRow(id, more),
    title_matched: false,
    best: {
      match_id: id * 100,
      role: "agent",
      excerpt: `…the \u0002loader\u0003 of ${id}…`,
      at: "2026-12-03T10:00:00Z",
      ...best,
    },
    matches: 1,
  }
}

export const INDEXED: ConversationSearchStatus = {
  enabled: true,
  building: false,
  done: 900,
  total: 900,
}

export const BUILDING: ConversationSearchStatus = {
  enabled: true,
  building: true,
  done: 320,
  total: 900,
}

/** A server at the other end of a transport: `call` is answered by the test,
 *  `emit` sends an event to who listens, `reconnect` has the link come back. */
export function fakeServer() {
  const call = vi.fn()
  const listeners = new Map<string, Set<(payload: unknown) => void>>()
  const reconnects = new Set<() => void>()
  const transport = {
    call,
    subscribe: async (event: string, handler: (payload: unknown) => void) => {
      const handlers = listeners.get(event) ?? new Set()
      listeners.set(event, handlers.add(handler))
      return () => {
        handlers.delete(handler)
      }
    },
    onReconnect: (callback: () => void) => {
      reconnects.add(callback)
      return () => {
        reconnects.delete(callback)
      }
    },
    isDesktop: () => false,
  } as unknown as Transport
  return {
    call,
    transport,
    emit: (event: string, payload: unknown) => {
      for (const handler of [...(listeners.get(event) ?? [])]) handler(payload)
    },
    reconnect: () => {
      for (const callback of [...reconnects]) callback()
    },
    /** What was asked with `command`, call by call. */
    asked: (command: string): Record<string, unknown>[] =>
      call.mock.calls
        .filter(([name]) => name === command)
        .map(([, args]) => args as Record<string, unknown>),
  }
}

export type FakeServer = ReturnType<typeof fakeServer>
