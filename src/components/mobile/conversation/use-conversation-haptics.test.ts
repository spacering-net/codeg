import { renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

import type { AgentRequest } from "@/lib/agent-contract"

const h = vi.hoisted(() => {
  const conns = new Map<string, Record<string, unknown>>()
  const subs = new Map<string, Set<() => void>>()
  const requests = new Map<number, unknown[]>()
  const runtimeSubs = new Set<() => void>()
  return {
    conns,
    requests,
    tabs: [] as { id: string; conversationId: number | null }[],
    haptic: vi.fn(),
    store: {
      getConnection: (key: string) => conns.get(key),
      subscribeKey: (key: string, cb: () => void) => {
        const set = subs.get(key) ?? new Set()
        set.add(cb)
        subs.set(key, set)
        return () => set.delete(cb)
      },
    },
    runtime: {
      getState: () => ({}),
      subscribe: (cb: () => void) => {
        runtimeSubs.add(cb)
        return () => runtimeSubs.delete(cb)
      },
    },
    change(key: string, patch: Record<string, unknown>) {
      conns.set(key, { ...conns.get(key), ...patch })
      for (const cb of subs.get(key) ?? []) cb()
    },
    setRequests(conversationId: number, list: unknown[]) {
      requests.set(conversationId, list)
      for (const cb of runtimeSubs) cb()
    },
  }
})

vi.mock("@/contexts/acp-connections-context", () => ({
  useConnectionStore: () => h.store,
}))
vi.mock("@/lib/native-shell", () => ({ nativeHaptic: h.haptic }))
vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: h.runtime,
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectOpenRequests: (_state: unknown, conversationId: number) =>
    h.requests.get(conversationId) ?? [],
}))
vi.mock("@/stores/tab-store", () => ({
  useTabStore: { getState: () => ({ tabs: h.tabs }) },
}))

import {
  hapticFor,
  hapticSnapshot,
  useConversationHaptics,
} from "./use-conversation-haptics"

const NO_AGENTS = { agentsAtWork: [], agentsMail: false, agentsAsks: false }
const common = { request_id: "r", response_route: "live" } as const

/** One open request of every kind a card renders. */
const EVERY_KIND: AgentRequest[] = [
  {
    ...common,
    type: "approval",
    subject: "tool",
    title: "Run command?",
    options: [],
  },
  {
    ...common,
    type: "approval",
    subject: "plan",
    title: "Plan",
    options: [],
  },
  {
    ...common,
    type: "approval",
    subject: "workspace_trust",
    title: "Trust this folder?",
    options: [],
  },
  { ...common, type: "question", questions: [] },
  { ...common, type: "form", message: "Details", fields: [] },
  { ...common, type: "url", message: "Sign in", url: "https://x.test" },
  { ...common, type: "unknown" },
]

afterEach(() => {
  h.conns.clear()
  h.requests.clear()
  h.tabs.length = 0
  h.haptic.mockClear()
})

describe("hapticFor", () => {
  const idle = { prompting: false, working: false, waiting: false }
  const running = { prompting: true, working: true, waiting: false }
  const asking = { prompting: true, working: true, waiting: true }

  it("taps for a turn starting and ending", () => {
    expect(hapticFor(idle, running)).toBe("light")
    expect(hapticFor(running, idle)).toBe("success")
    expect(hapticFor(running, running)).toBeNull()
  })

  it("taps for the end once the agents it started are done too", () => {
    const left = { prompting: false, working: true, waiting: false }
    expect(hapticFor(running, left)).toBeNull()
    expect(hapticFor(left, idle)).toBe("success")
    const connection = { status: "connected" as const, ...NO_AGENTS }
    const agent = { conversation_id: 7, title: "tests" }
    expect(
      hapticSnapshot({ ...connection, agentsAtWork: [agent] }, [])
    ).toEqual(left)
    // Asked in a turn that has ended: not done before it is answered.
    expect(hapticSnapshot({ ...connection, agentsAsks: true }, [])).toEqual(
      left
    )
    expect(hapticSnapshot(connection, [])).toEqual(idle)
  })

  it("warns when something starts waiting for the person, over the rest", () => {
    expect(hapticFor(running, asking)).toBe("warning")
    expect(hapticFor(idle, asking)).toBe("warning")
    expect(hapticFor(asking, running)).toBeNull()
  })

  it("reads what waits from any kind of request", () => {
    for (const request of EVERY_KIND) {
      expect(hapticSnapshot(undefined, [request]).waiting).toBe(true)
    }
    expect(hapticSnapshot(undefined, [])).toEqual({
      prompting: false,
      working: false,
      waiting: false,
    })
  })
})

describe("useConversationHaptics", () => {
  it("taps for changes of the conversation on screen only", () => {
    h.tabs.push(
      { id: "t1", conversationId: 1 },
      { id: "t2", conversationId: 2 }
    )
    h.conns.set("t1", { status: "prompting", ...NO_AGENTS })
    const { rerender, unmount } = renderHook(
      ({ id }: { id: string | null }) => useConversationHaptics(id),
      { initialProps: { id: "t1" as string | null } }
    )
    // Opened mid-turn: nothing yet.
    expect(h.haptic).not.toHaveBeenCalled()
    h.setRequests(1, [EVERY_KIND[0]])
    h.setRequests(1, [])
    h.change("t1", { status: "connected" })
    expect(h.haptic.mock.calls).toEqual([["warning"], ["success"]])
    // Another conversation's turn and requests tap nothing.
    h.change("t2", { status: "prompting", ...NO_AGENTS })
    h.setRequests(2, [EVERY_KIND[3]])
    expect(h.haptic).toHaveBeenCalledTimes(2)
    rerender({ id: null })
    h.change("t1", { status: "prompting" })
    h.setRequests(1, [EVERY_KIND[0]])
    expect(h.haptic).toHaveBeenCalledTimes(2)
    unmount()
  })

  it("taps once while requests stay open, again for a new one after", () => {
    h.tabs.push({ id: "t1", conversationId: 1 })
    h.conns.set("t1", { status: "prompting", ...NO_AGENTS })
    renderHook(() => useConversationHaptics("t1"))
    h.setRequests(1, [EVERY_KIND[0]])
    // A second request queued behind the first: still waiting, no tap.
    h.setRequests(1, [EVERY_KIND[0], EVERY_KIND[3]])
    h.setRequests(1, [])
    h.setRequests(1, [EVERY_KIND[4]])
    expect(h.haptic.mock.calls).toEqual([["warning"], ["warning"]])
  })

  it("taps nothing for a request already open when the conversation opens", () => {
    h.tabs.push({ id: "t1", conversationId: 1 })
    h.requests.set(1, [EVERY_KIND[0]])
    renderHook(() => useConversationHaptics("t1"))
    h.setRequests(1, [EVERY_KIND[0]])
    expect(h.haptic).not.toHaveBeenCalled()
  })
})
