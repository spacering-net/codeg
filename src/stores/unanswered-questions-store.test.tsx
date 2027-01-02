import { act, renderHook, waitFor } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  atWork: vi.fn(),
  changed: null as (() => void) | null,
  reconnect: null as (() => void) | null,
}))
vi.mock("@/lib/api", () => ({ getCollabAtWork: h.atWork }))
vi.mock("@/lib/platform", () => ({
  subscribe: async (_event: string, handler: () => void) => {
    h.changed = handler
    return () => {
      h.changed = null
    }
  },
  onTransportReconnect: (handler: () => void) => {
    h.reconnect = handler
    return () => {
      h.reconnect = null
    }
  },
}))

import {
  useHasUnansweredQuestion,
  useUnansweredQuestions,
} from "./unanswered-questions-store"

const says = (asking: number[]) =>
  h.atWork.mockResolvedValue({ roots: [], asking })

beforeEach(() => {
  h.atWork.mockReset()
})

describe("unanswered questions", () => {
  it("follows what the backend says, and lets go with the last reader", async () => {
    says([3])
    const list = renderHook(() => useUnansweredQuestions())
    const one = renderHook(() => useHasUnansweredQuestion(3))
    await waitFor(() => expect(one.result.current).toBe(true))
    expect([...list.result.current]).toEqual([3])
    // One read for both of them.
    expect(h.atWork).toHaveBeenCalledOnce()

    says([])
    await act(async () => h.changed?.())
    await waitFor(() => expect(one.result.current).toBe(false))

    says([5])
    await act(async () => h.reconnect?.())
    await waitFor(() => expect([...list.result.current]).toEqual([5]))

    list.unmount()
    one.unmount()
    expect(h.changed).toBeNull()
    expect(h.reconnect).toBeNull()
  })

  it("keeps the marks when a read fails", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {})
    says([3])
    const { result } = renderHook(() => useUnansweredQuestions())
    await waitFor(() => expect(result.current.has(3)).toBe(true))
    h.atWork.mockRejectedValue(new Error("offline"))
    await act(async () => h.changed?.())
    expect(result.current.has(3)).toBe(true)
  })
})
