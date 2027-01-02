import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  resetCollabTrees,
  shareCollabTree,
  useCollabSelect,
  useCollabTree,
} from "@/hooks/use-collab-tree"
import { collabAgent, type CollabTree } from "@/lib/collab"
import {
  collabAgentFixture as agent,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"

const h = vi.hoisted(() => ({
  getCollabTree: vi.fn<(id: number) => Promise<unknown>>(),
  changed: null as ((payload: { root_id: number }) => void) | null,
  reconnected: null as (() => void) | null,
}))

vi.mock("@/lib/api", () => ({ getCollabTree: h.getCollabTree }))
vi.mock("@/lib/platform", () => ({
  subscribe: async (_: string, handler: typeof h.changed) => {
    h.changed = handler
    return () => {
      h.changed = null
    }
  },
  onTransportReconnect: (handler: () => void) => {
    h.reconnected = handler
    return () => {
      h.reconnected = null
    }
  },
}))

const tick = () => new Promise((resolve) => setTimeout(resolve, 0))
const settle = () => act(tick)
const change = (root_id: number) =>
  act(async () => {
    h.changed?.({ root_id })
    await tick()
  })

/** The next read waits for this to be called. */
function heldRead() {
  let answer: (value: CollabTree) => void = () => {}
  let fail: (error: Error) => void = () => {}
  h.getCollabTree.mockImplementationOnce(
    () =>
      new Promise((resolve, reject) => {
        answer = resolve
        fail = reject
      })
  )
  return {
    answer: (value: CollabTree) =>
      act(async () => {
        answer(value)
        await tick()
      }),
    fail: () =>
      act(async () => {
        fail(new Error("offline"))
        await tick()
      }),
  }
}

let tree: CollabTree

beforeEach(() => {
  tree = collabTreeFixture([
    agent({ conversation_id: 7, title: "tests" }),
    agent({ conversation_id: 8, title: "docs" }),
  ])
  h.getCollabTree.mockReset()
  h.getCollabTree.mockImplementation(async (id) =>
    [1, 7, 8].includes(id) ? structuredClone(tree) : null
  )
})

afterEach(() => {
  cleanup()
  resetCollabTrees()
})

describe("useCollabTree", () => {
  it("shares one tree among those that show it", async () => {
    const root = renderHook(() => useCollabTree(1))
    await settle()
    const child = renderHook(() => useCollabTree(7))
    await settle()
    expect(root.result.current).toEqual(tree)
    expect(child.result.current).toBe(root.result.current)
  })

  it("reads again when its tree changed, and only then", async () => {
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    await change(2)
    expect(h.getCollabTree).toHaveBeenCalledTimes(1)

    tree.agents[0].status = "completed"
    await change(1)
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
    expect(result.current?.agents[0].status).toBe("completed")
  })

  it("reads once more when the tree changes while it is being read", async () => {
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    const slow = heldRead()
    await change(1)
    tree.agents[0].status = "completed"
    await change(1)
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
    await slow.answer(collabTreeFixture([agent({ conversation_id: 7 })]))
    expect(h.getCollabTree).toHaveBeenCalledTimes(3)
    expect(result.current?.agents[0].status).toBe("completed")
  })

  it("reads once more when the link was down while it was being read", async () => {
    const slow = heldRead()
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    act(() => h.reconnected?.())
    expect(h.getCollabTree).toHaveBeenCalledTimes(1)
    await slow.answer(collabTreeFixture([]))
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
    expect(result.current).toEqual(tree)
  })

  it("reads a tree it never got when one changes", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const slow = heldRead()
    // One of its agents: which tree it is in isn't known.
    const { result } = renderHook(() => useCollabTree(7))
    await settle()
    // Heard while it was being read, and once more after.
    h.getCollabTree.mockRejectedValueOnce(new Error("offline"))
    await change(1)
    await slow.fail()
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
    expect(result.current).toBeNull()
    await change(1)
    expect(result.current).toEqual(tree)
    warn.mockRestore()
  })

  it("doesn't trust an answer that came while nobody listened", async () => {
    const slow = heldRead()
    const shown = renderHook(() => useCollabTree(1))
    await settle()
    shown.unmount()
    await slow.answer(collabTreeFixture([]))
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    expect(result.current).toEqual(tree)
  })

  it("hears when a conversation in no tree starts its first agent", async () => {
    h.getCollabTree.mockResolvedValue(null)
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    expect(result.current).toBeNull()
    h.getCollabTree.mockResolvedValue(tree)
    await change(1)
    expect(result.current?.agents).toHaveLength(2)
  })

  it("reads nothing nobody shows, and reads it when somebody does again", async () => {
    const shown = renderHook(() => useCollabTree(1))
    await settle()
    shown.unmount()
    await change(1)
    expect(h.getCollabTree).toHaveBeenCalledTimes(1)

    const again = renderHook(() => useCollabTree(1))
    // What there was, until the answer.
    expect(again.result.current).toEqual(tree)
    await settle()
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
  })

  it("reads again after the link was down, and keeps what it has when that fails", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const { result } = renderHook(() => useCollabTree(1))
    await settle()
    h.getCollabTree.mockRejectedValueOnce(new Error("offline"))
    await act(async () => {
      h.reconnected?.()
      await tick()
    })
    expect(h.getCollabTree).toHaveBeenCalledTimes(2)
    expect(result.current).toEqual(tree)
    warn.mockRestore()
  })
})

describe("useCollabSelect", () => {
  it("renders a card again only for its own agent", async () => {
    let renders = 0
    const { result } = renderHook(() => {
      renders += 1
      return useCollabSelect(1, (now) => collabAgent(now, 7))
    })
    await settle()
    expect(result.current?.title).toBe("tests")
    const before = renders

    tree.agents[1].status = "completed"
    await change(1)
    expect(renders).toBe(before)

    tree.agents[0].status = "completed"
    await change(1)
    expect(result.current?.status).toBe("completed")
    expect(renders).toBe(before + 1)
  })
})

describe("shareCollabTree", () => {
  it("is the tree before when nothing in it changed", () => {
    expect(shareCollabTree(tree, structuredClone(tree))).toBe(tree)
    const paused = { ...structuredClone(tree), root_paused: true }
    const shared = shareCollabTree(tree, paused)
    expect(shared).not.toBe(tree)
    expect(shared.agents).toBe(tree.agents)
  })
})
