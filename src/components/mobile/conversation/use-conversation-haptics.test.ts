import { renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => {
  const conns = new Map<string, Record<string, unknown>>()
  const subs = new Map<string, Set<() => void>>()
  return {
    conns,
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
    change(key: string, patch: Record<string, unknown>) {
      conns.set(key, { ...conns.get(key), ...patch })
      for (const cb of subs.get(key) ?? []) cb()
    },
  }
})

vi.mock("@/contexts/acp-connections-context", () => ({
  useConnectionStore: () => h.store,
}))
vi.mock("@/lib/native-shell", () => ({ nativeHaptic: h.haptic }))

import {
  hapticFor,
  hapticSnapshot,
  useConversationHaptics,
} from "./use-conversation-haptics"

afterEach(() => {
  h.conns.clear()
  h.haptic.mockClear()
})

describe("hapticFor", () => {
  const idle = { prompting: false, waiting: false }
  const running = { prompting: true, waiting: false }
  const asking = { prompting: true, waiting: true }

  it("taps for a turn starting and ending", () => {
    expect(hapticFor(idle, running)).toBe("light")
    expect(hapticFor(running, idle)).toBe("success")
    expect(hapticFor(running, running)).toBeNull()
  })

  it("warns when something starts waiting for the person, over the rest", () => {
    expect(hapticFor(running, asking)).toBe("warning")
    expect(hapticFor(idle, asking)).toBe("warning")
    expect(hapticFor(asking, running)).toBeNull()
  })

  it("reads what waits from any kind of request", () => {
    for (const field of [
      "pendingPermission",
      "pendingQuestion",
      "pendingAskQuestion",
      "pendingPlanApproval",
    ]) {
      expect(hapticSnapshot({ [field]: {} } as never).waiting).toBe(true)
    }
    expect(hapticSnapshot(undefined)).toEqual({
      prompting: false,
      waiting: false,
    })
  })
})

describe("useConversationHaptics", () => {
  it("taps for changes of the conversation on screen only", () => {
    h.conns.set("t1", { status: "prompting" })
    const { rerender, unmount } = renderHook(
      ({ id }: { id: string | null }) => useConversationHaptics(id),
      { initialProps: { id: "t1" as string | null } }
    )
    // Opened mid-turn: nothing yet.
    expect(h.haptic).not.toHaveBeenCalled()
    h.change("t1", { pendingPermission: { request_id: "r" } })
    h.change("t1", { pendingPermission: null, status: "connected" })
    expect(h.haptic.mock.calls).toEqual([["warning"], ["success"]])
    h.change("t2", { status: "prompting" })
    expect(h.haptic).toHaveBeenCalledTimes(2)
    rerender({ id: null })
    h.change("t1", { status: "prompting" })
    expect(h.haptic).toHaveBeenCalledTimes(2)
    unmount()
  })
})
