import { beforeEach, describe, expect, it, vi } from "vitest"
import {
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

import { lacksContentSearch, searchOnce } from "./search-once"

/** "No such command", as each way to a server puts it. */
const NO_SUCH_COMMAND: [string, unknown][] = [
  [
    "a browser, the phone app and the relay",
    {
      code: "not_implemented",
      message:
        "API endpoint 'conversation_search' is not available in web mode",
    },
  ],
  [
    "a browser behind a proxy that has a page of its own",
    { code: "network_error", message: "HTTP 404" },
  ],
  [
    "a remote workspace window",
    {
      code: "network_error",
      message: "Remote returned HTTP 501 Not Implemented",
      detail: '{"code":"not_implemented"}',
    },
  ],
  ["the desktop app", "Command conversation_search not found"],
]

describe("a server without the search", () => {
  it.each(NO_SUCH_COMMAND)("is told by what it says to %s", (_way, error) => {
    expect(lacksContentSearch(error)).toBe(true)
  })

  it.each([
    { code: "network_error", message: "HTTP 502" },
    { code: "network_error", message: "Remote returned HTTP 500 Error" },
    { code: "network_error", message: "Remote HTTP request failed" },
    { code: "db_error", message: "database is locked" },
    { code: "not_found", message: "No such conversation" },
    new Error("Request timed out"),
    new TypeError("Failed to fetch"),
    null,
  ])("is not told by %j", (error) => {
    expect(lacksContentSearch(error)).toBe(false)
  })
})

describe("one search", () => {
  let server: FakeServer
  beforeEach(() => {
    server = fakeServer()
    link.server = server
  })

  it("asks for titles and contents", async () => {
    const results = { hits: [messageHit(1)], more: true, status: INDEXED }
    server.call.mockResolvedValue(results)

    await expect(searchOnce("loader", [3], "codex")).resolves.toEqual(results)
    expect(server.asked("conversation_search")).toEqual([
      { query: { query: "loader", folder_ids: [3], agent_types: ["codex"] } },
    ])
  })

  it("lists an agent's conversations when there are no words", async () => {
    server.call.mockResolvedValue([conversationRow(1)])

    const answer = await searchOnce("", null, "codex")
    expect(answer).toEqual({
      hits: [
        {
          conversation: conversationRow(1),
          title_matched: false,
          best: null,
          matches: 0,
        },
      ],
      more: false,
      status: null,
    })
    expect(server.asked("conversation_search")).toEqual([])
    expect(server.asked("list_all_conversations")).toMatchObject([
      { folderIds: null, search: null, agentType: "codex" },
    ])
  })

  it.each(NO_SUCH_COMMAND)(
    "goes back to titles when there is no more (%s), and stays with them",
    async (_way, error) => {
      server.call.mockImplementation(async (command: string) => {
        if (command === "conversation_search") throw error
        return [conversationRow(1), conversationRow(2)]
      })

      const answer = await searchOnce("loader", [3], null)
      expect(answer.status).toBeNull()
      expect(answer.hits.map((hit) => hit.conversation.id)).toEqual([1, 2])
      expect(answer.hits.every((hit) => hit.title_matched)).toBe(true)
      expect(server.asked("list_all_conversations")).toMatchObject([
        { folderIds: [3], search: "loader", agentType: null },
      ])

      await searchOnce("loader f", [3], null)
      expect(server.asked("conversation_search")).toHaveLength(1)
      expect(server.asked("list_all_conversations")).toHaveLength(2)

      // Back after a break, it may be a newer one.
      server.reconnect()
      await searchOnce("loader fa", [3], null)
      expect(server.asked("conversation_search")).toHaveLength(2)
    }
  )

  it("tries again after a 404 that came from something in between", async () => {
    server.call.mockRejectedValue({
      code: "network_error",
      message: "HTTP 404",
    })
    await expect(searchOnce("loader", null, null)).rejects.toBeTruthy()

    const results = { hits: [], more: false, status: INDEXED }
    server.call.mockResolvedValue(results)
    await expect(searchOnce("loader", null, null)).resolves.toEqual(results)
  })

  it("asks another server afresh", async () => {
    server.call.mockImplementation(async (command: string) => {
      if (command === "conversation_search") {
        throw { code: "not_implemented", message: "no" }
      }
      return []
    })
    await searchOnce("loader", null, null)

    const other = fakeServer()
    link.server = other
    other.call.mockResolvedValue({ hits: [], more: false, status: INDEXED })
    await searchOnce("loader", null, null)
    expect(other.asked("conversation_search")).toHaveLength(1)
  })

  it("lists no more than a screen can hold, and says so", async () => {
    server.call.mockResolvedValue(
      Array.from({ length: 201 }, (_, i) => conversationRow(i + 1))
    )
    const answer = await searchOnce("", null, "codex")
    expect(answer.hits).toHaveLength(200)
    expect(answer.more).toBe(true)
  })

  it("passes on any other failure", async () => {
    const error = { code: "db_error", message: "database is locked" }
    server.call.mockRejectedValue(error)
    await expect(searchOnce("loader", null, null)).rejects.toBe(error)
    expect(server.asked("list_all_conversations")).toEqual([])
  })
})
