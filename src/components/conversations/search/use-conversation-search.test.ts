import { act, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { CONVERSATION_SEARCH_STATUS_EVENT } from "@/lib/api/conversation-search"
import {
  BUILDING,
  INDEXED,
  conversationRow,
  fakeServer,
  messageHit,
  type FakeServer,
} from "./test-fixtures"

const link = vi.hoisted(() => ({ server: null as unknown }))

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  getTransport: () => (link.server as FakeServer).transport,
}))

import {
  useConversationSearch,
  type ConversationSearchInput,
} from "./use-conversation-search"

const START: ConversationSearchInput = {
  query: "",
  folderIds: null,
  agentType: null,
  enabled: true,
}

let server: FakeServer

beforeEach(() => {
  vi.useFakeTimers()
  server = fakeServer()
  link.server = server
})

afterEach(() => {
  vi.useRealTimers()
})

/** Each `conversation_search` waits for the test to answer it. */
function answeredByHand() {
  const pending: {
    query: string
    answer: (ids: number[], status?: typeof INDEXED) => Promise<void>
    fail: () => Promise<void>
  }[] = []
  server.call.mockImplementation(
    (command: string, args: { query: { query: string } }) => {
      if (command === "conversation_search_status") {
        return Promise.resolve(INDEXED)
      }
      return new Promise((resolve, reject) => {
        pending.push({
          query: args.query.query,
          answer: (ids, status = INDEXED) =>
            act(async () => {
              resolve({
                hits: ids.map((id) => messageHit(id)),
                more: false,
                status,
              })
              await vi.advanceTimersByTimeAsync(0)
            }),
          fail: () =>
            act(async () => {
              reject(new TypeError("Failed to fetch"))
              await vi.advanceTimersByTimeAsync(0)
            }),
        })
      })
    }
  )
  return pending
}

async function wait(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

function renderSearch(input: Partial<ConversationSearchInput> = {}) {
  let current = { ...START, ...input }
  const view = renderHook((props) => useConversationSearch(props), {
    initialProps: current,
  })
  return {
    ids: () => view.result.current.hits.map((hit) => hit.conversation.id),
    now: () => view.result.current,
    set: (next: Partial<ConversationSearchInput>) => {
      current = { ...current, ...next }
      view.rerender(current)
    },
    unmount: view.unmount,
  }
}

describe("useConversationSearch", () => {
  it("searches once typing pauses, for the last text", async () => {
    const pending = answeredByHand()
    const search = renderSearch()
    expect(search.now()).toMatchObject({ searching: false, status: null })

    search.set({ query: "lo" })
    expect(search.now().searching).toBe(true)
    await wait(200)
    search.set({ query: "loader " })
    await wait(299)
    expect(pending).toHaveLength(0)
    await wait(1)
    expect(pending.map((ask) => ask.query)).toEqual(["loader"])

    await pending[0].answer([1, 2])
    expect(search.ids()).toEqual([1, 2])
    expect(search.now()).toMatchObject({
      searching: false,
      failed: false,
      status: INDEXED,
    })
    // The same words with other space around them are the same search.
    search.set({ query: " loader" })
    expect(search.now().searching).toBe(false)
  })

  it("doesn't let a slow old answer cover a newer one", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "load" })
    await wait(300)
    search.set({ query: "loader" })
    await wait(300)
    expect(pending.map((ask) => ask.query)).toEqual(["load", "loader"])

    await pending[1].answer([2])
    await pending[0].answer([1])
    expect(search.ids()).toEqual([2])
  })

  it("doesn't take an old answer for the new one's either", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "load" })
    await wait(300)
    search.set({ query: "loader" })
    await pending[0].answer([1])
    expect(search.ids()).toEqual([])
    expect(search.now().searching).toBe(true)
  })

  it("searches again in other folders or for another agent", async () => {
    server.call.mockResolvedValue({ hits: [], more: false, status: INDEXED })
    const search = renderSearch({ query: "loader" })
    await wait(300)
    // The same folders in a new array are the same folders.
    search.set({ folderIds: [3] })
    await wait(300)
    search.set({ folderIds: [3] })
    await wait(300)
    search.set({ agentType: "codex" })
    await wait(300)
    expect(
      server.asked("conversation_search").map(({ query }) => query)
    ).toEqual([
      { query: "loader", folder_ids: null, agent_types: null },
      { query: "loader", folder_ids: [3], agent_types: null },
      { query: "loader", folder_ids: [3], agent_types: ["codex"] },
    ])
  })

  it("keeps what it found while it is off, and searches nothing", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "load" })
    await wait(300)
    await pending[0].answer([1])

    search.set({ enabled: false, query: "loader" })
    await wait(1000)
    expect(pending).toHaveLength(1)
    expect(search.ids()).toEqual([1])

    search.set({ enabled: true })
    await wait(300)
    expect(pending.map((ask) => ask.query)).toEqual(["load", "loader"])
  })

  it("has nothing left once the input is empty, not even for later", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "loader" })
    await wait(300)
    await pending[0].answer([1])

    search.set({ query: "" })
    expect(search.now()).toEqual({
      hits: [],
      more: false,
      status: null,
      searching: false,
      failed: false,
    })
    search.set({ query: "loader" })
    expect(search.ids()).toEqual([])
    await wait(300)
    expect(pending).toHaveLength(2)
  })

  it("lists an agent's conversations without words, and no status", async () => {
    server.call.mockResolvedValue([conversationRow(1)])
    const search = renderSearch({ agentType: "codex" })
    await wait(300)
    expect(search.ids()).toEqual([1])
    expect(search.now().status).toBeNull()
    expect(server.asked("conversation_search")).toEqual([])
  })

  it("tells a failure from finding nothing, and tries again once reconnected", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "loader" })
    await wait(300)
    await pending[0].fail()
    expect(search.now()).toMatchObject({
      hits: [],
      searching: false,
      failed: true,
    })

    await act(async () => server.reconnect())
    expect(search.now()).toMatchObject({ searching: true, failed: false })
    await wait(300)
    await pending[1].answer([])
    expect(search.now()).toMatchObject({ hits: [], failed: false })
  })

  it("follows the index as it is built", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "loader" })
    const tell = (status: typeof BUILDING) =>
      act(() => server.emit(CONVERSATION_SEARCH_STATUS_EVENT, status))
    await wait(0)
    tell({ ...BUILDING, done: 310 })
    // Not before there is an answer it counts for.
    expect(search.now().status).toBeNull()

    await wait(300)
    await pending[0].answer([1], BUILDING)
    expect(search.now().status).toEqual(BUILDING)
    tell({ ...BUILDING, done: 400 })
    expect(search.now().status?.done).toBe(400)
    expect(pending).toHaveLength(1)

    // Built: what was missing from the answer can be found now.
    tell(INDEXED)
    expect(search.now()).toMatchObject({ status: INDEXED, searching: true })
    expect(search.ids()).toEqual([1])
    await wait(300)
    await pending[1].answer([1, 2])
    expect(search.ids()).toEqual([1, 2])
    expect(search.now()).toMatchObject({ status: INDEXED, searching: false })
  })

  it.each([true, false])(
    "searches again once the content search was turned on or off: %s",
    async (enabled) => {
      const pending = answeredByHand()
      const search = renderSearch({ query: "loader" })
      await wait(300)
      await pending[0].answer([1], { ...INDEXED, enabled: !enabled })
      act(() =>
        server.emit(CONVERSATION_SEARCH_STATUS_EVENT, { ...INDEXED, enabled })
      )
      expect(search.now().searching).toBe(true)
      await wait(300)
      await pending[1].answer([2], { ...INDEXED, enabled })
      expect(search.ids()).toEqual([2])
      expect(search.now().searching).toBe(false)
    }
  )

  it("believes what it heard during a search over the search's own word", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "loader" })
    await wait(300)
    act(() =>
      server.emit(CONVERSATION_SEARCH_STATUS_EVENT, { ...BUILDING, done: 500 })
    )
    await pending[0].answer([1], BUILDING)
    expect(search.now().status?.done).toBe(500)
  })

  it("asks no more once it is gone", async () => {
    const pending = answeredByHand()
    const search = renderSearch({ query: "loader" })
    search.unmount()
    await wait(1000)
    expect(pending).toHaveLength(0)
  })
})
