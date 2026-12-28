import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { DEFAULT_SOURCE_POLICY, type KindSources } from "@/lib/agent-contract"
import { listSources, SOURCES_CHANGED_EVENT } from "@/lib/api/sources"
import { onTransportReconnect, subscribe } from "@/lib/platform"

import {
  refreshSources,
  resetSourcesForTest,
  useSources,
  useSourcesStore,
} from "./sources-store"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: vi.fn(),
}))

const listed = vi.mocked(listSources)
const handlers = new Map<string, (payload: unknown) => void>()

function kind(name: string, ids: string[] = []): KindSources {
  return {
    kind: name,
    policy: DEFAULT_SOURCE_POLICY,
    sources: ids.map((id) => ({ id, source_type: "login", enabled: true })),
    next: { type: "no_source", why: { type: "not_set_up" } },
    add: {},
  }
}

/** The kinds held, each with its sources: `codex: codex@work`. */
function held(): string[] | undefined {
  return useSourcesStore
    .getState()
    .kinds?.map(
      (entry) => `${entry.kind}: ${entry.sources.map((s) => s.id).join(" ")}`
    )
}

function changed(name: string) {
  act(() => handlers.get(SOURCES_CHANGED_EVENT)?.({ kind: name }))
}

beforeEach(() => {
  resetSourcesForTest()
  handlers.clear()
  vi.mocked(subscribe).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as (payload: unknown) => void)
    return () => handlers.delete(event)
  })
  listed.mockResolvedValue([kind("claude_code"), kind("codex", ["codex"])])
})

afterEach(() => {
  cleanup()
  resetSourcesForTest()
  vi.clearAllMocks()
})

describe("useSources", () => {
  it("reads once for every reader, and answers the asked kind's", async () => {
    const one = renderHook(() => useSources("codex"))
    const all = renderHook(() => useSources())
    expect(one.result.current.current).toBeNull()
    await waitFor(() => expect(all.result.current.kinds).toHaveLength(2))
    expect(one.result.current.current?.kind).toBe("codex")
    expect(all.result.current.current).toBeNull()
    expect(listed).toHaveBeenCalledTimes(1)
    expect(listed).toHaveBeenCalledWith(undefined)
  })

  it("reads a changed kind by itself", async () => {
    renderHook(() => useSources())
    await waitFor(() => expect(held()).toHaveLength(2))
    listed.mockResolvedValueOnce([kind("codex", ["codex", "codex@work"])])
    changed("codex")
    await waitFor(() =>
      expect(held()).toEqual(["claude_code: ", "codex: codex codex@work"])
    )
    expect(listed).toHaveBeenLastCalledWith("codex")
  })

  it("stops listening with the last reader", async () => {
    const one = renderHook(() => useSources())
    const two = renderHook(() => useSources("codex"))
    await waitFor(() => expect(held()).toHaveLength(2))
    one.unmount()
    expect(handlers.has(SOURCES_CHANGED_EVENT)).toBe(true)
    two.unmount()
    expect(handlers.has(SOURCES_CHANGED_EVENT)).toBe(false)
    window.dispatchEvent(new Event("focus"))
    expect(listed).toHaveBeenCalledTimes(1)
  })

  it("keeps what it has when a read fails, and says why", async () => {
    const { result } = renderHook(() => useSources())
    await waitFor(() => expect(result.current.kinds).toHaveLength(2))
    listed.mockRejectedValueOnce(new Error("offline"))
    await act(() => result.current.refresh())
    expect(result.current.kinds).toHaveLength(2)
    expect(result.current.error).toContain("offline")
    await act(() => result.current.refresh())
    expect(result.current.error).toBeNull()
  })
})

describe("a window that gets the focus", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  async function pass(ms: number) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms)
    })
  }

  async function focus() {
    window.dispatchEvent(new Event("focus"))
    await pass(0)
  }

  it("reads everything, but not again and again", async () => {
    renderHook(() => useSources())
    await pass(0)
    expect(listed).toHaveBeenCalledTimes(1)
    await pass(60_000)
    listed.mockResolvedValue([kind("codex", ["codex@work"])])
    await focus()
    expect(held()).toEqual(["codex: codex@work"])
    expect(listed).toHaveBeenLastCalledWith(undefined)

    // Soon after, once for them all, and as late as that.
    listed.mockResolvedValue([kind("codex", ["codex@new"])])
    await pass(1_000)
    await focus()
    await pass(3_000)
    await focus()
    await pass(5_999)
    expect(listed).toHaveBeenCalledTimes(2)
    await pass(1)
    expect(listed).toHaveBeenCalledTimes(3)
    expect(held()).toEqual(["codex: codex@new"])
    await pass(60_000)
    expect(listed).toHaveBeenCalledTimes(3)
  })

  it("reads after every one, however they come", async () => {
    const start = Date.now()
    const reads: number[] = []
    listed.mockImplementation(async () => {
      reads.push((Date.now() - start) / 1000)
      return []
    })
    renderHook(() => useSources())
    await pass(0)
    for (const at of [4, 12, 24]) {
      await pass(start + at * 1000 - Date.now())
      await focus()
    }
    await pass(60_000)
    expect(reads).toEqual([0, 10, 20, 30])
  })

  it("still hears at once of everything else", async () => {
    let reconnected = () => {}
    vi.mocked(onTransportReconnect).mockImplementation((handler) => {
      reconnected = handler
      return () => {}
    })
    renderHook(() => useSources())
    await pass(0)
    await focus()
    changed("codex")
    expect(listed).toHaveBeenLastCalledWith("codex")
    act(() => reconnected())
    expect(listed).toHaveBeenCalledTimes(3)
    expect(listed).toHaveBeenLastCalledWith(undefined)
    // That was a read of everything after the focus too.
    await pass(60_000)
    expect(listed).toHaveBeenCalledTimes(3)
  })

  it("reads nothing once nobody shows it any more", async () => {
    const { unmount } = renderHook(() => useSources())
    await pass(0)
    await focus()
    unmount()
    await pass(60_000)
    expect(listed).toHaveBeenCalledTimes(1)
  })
})

describe("answers that come in another order", () => {
  /** Answers each call by hand. */
  function byHand() {
    const answers: ((list: KindSources[]) => void)[] = []
    listed.mockImplementation(
      () => new Promise((resolve) => answers.push(resolve))
    )
    return answers
  }

  it("keep the newer reading of a kind", async () => {
    const answers = byHand()
    const whole = refreshSources()
    const one = refreshSources("codex")
    answers[1]([kind("codex", ["codex@new"])])
    await one
    // Nothing to put it in yet: the whole list is still on its way.
    expect(held()).toBeUndefined()
    answers[0]([kind("claude_code"), kind("codex", ["codex@old"])])
    await whole
    expect(held()).toEqual(["claude_code: ", "codex: codex@new"])
  })

  it("never go back to an older reading", async () => {
    const answers = byHand()
    const older = refreshSources("codex")
    const newer = refreshSources()
    answers[1]([kind("codex", ["codex@new"])])
    await newer
    answers[0]([kind("codex", ["codex@old"])])
    await older
    expect(held()).toEqual(["codex: codex@new"])
  })

  it("drop a kind that is gone", async () => {
    await refreshSources()
    listed.mockResolvedValueOnce([])
    await refreshSources("codex")
    expect(held()).toEqual(["claude_code: "])
  })
})
