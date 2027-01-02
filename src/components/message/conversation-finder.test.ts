import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { ConversationFindMatch } from "@/lib/api/conversation-search"
import type { JumpTarget } from "@/stores/conversation-jump-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
} from "@/stores/conversation-runtime-store"
import {
  FIXTURE_CONNECTION,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"

const { api } = vi.hoisted(() => ({
  api: { find: vi.fn(), history: vi.fn() },
}))

vi.mock("@/lib/api/conversation-search", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/conversation-search")>()),
  findInConversation: api.find,
}))
vi.mock("@/lib/api/history-transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/history-transcript")>()),
  getConversationTranscript: api.history,
}))

import {
  ConversationFinder,
  FIND_DEBOUNCE_MS,
  findInShown,
} from "./conversation-finder"

const match = (itemId: string, turnIndex: number): ConversationFindMatch => ({
  place: { turn_index: turnIndex, item_id: itemId },
  role: "owner",
  count: 1,
})
const FIRST = match("u1", 0)
const SECOND = match("a2", 1)
const THIRD = match("u3", 2)

function deferred<T>() {
  let resolve: (value: T) => void = () => {}
  const promise = new Promise<T>((r) => {
    resolve = r
  })
  return { promise, resolve }
}

function finding(...matches: ConversationFindMatch[]) {
  const find = vi.fn<(words: string) => Promise<ConversationFindMatch[]>>()
  find.mockResolvedValue(matches)
  const leave = vi.fn()
  const goTo = vi.fn<(target: JumpTarget) => () => void>(() => leave)
  const finder = new ConversationFinder(find, goTo)
  /** The messages the thread was taken to. */
  const wentTo = () =>
    goTo.mock.calls.map(([target]) =>
      "place" in target ? target.place.item_id : null
    )
  return { finder, find, wentTo, leave }
}

const rest = (ms = FIND_DEBOUNCE_MS) => vi.advanceTimersByTimeAsync(ms)

beforeEach(() => {
  vi.useFakeTimers()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  resetConversationRuntimeStore()
  api.find.mockReset()
  api.history.mockReset()
})

afterEach(() => {
  resetConversationRuntimeStore()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe("looking for words", () => {
  it("waits for them to rest, and starts from the last message", async () => {
    const { finder, find, wentTo } = finding(FIRST, SECOND, THIRD)
    finder.look("ca")
    await rest(FIND_DEBOUNCE_MS - 1)
    finder.look("cache")
    await rest(FIND_DEBOUNCE_MS - 1)
    expect(find).not.toHaveBeenCalled()
    expect(finder.read()).toEqual({ words: "cache", answer: null })

    await rest(1)
    expect(find.mock.calls).toEqual([["cache"]])
    expect(finder.read().answer).toEqual({
      words: "cache",
      matches: [FIRST, SECOND, THIRD],
      at: 2,
    })
    expect(wentTo()).toEqual(["u3"])
  })

  it("stays at a message that has the new words as well", async () => {
    const { finder, find, wentTo } = finding(FIRST, SECOND, THIRD)
    finder.look("cache")
    await rest()
    finder.step(-1)
    expect(wentTo()).toEqual(["u3", "a2"])

    find.mockResolvedValue([SECOND, THIRD])
    finder.look("cache key")
    // Until they are looked for, the last answer stands.
    expect(finder.read().answer?.words).toBe("cache")
    await rest()
    expect(finder.read().answer).toMatchObject({ words: "cache key", at: 0 })
    expect(wentTo()).toEqual(["u3", "a2"])

    find.mockResolvedValue([FIRST, THIRD])
    finder.look("cache miss")
    await rest()
    expect(finder.read().answer?.at).toBe(1)
    expect(wentTo()).toEqual(["u3", "a2", "u3"])
  })

  it("gives up the way to a message once its words are gone", async () => {
    const { finder, find, leave } = finding(THIRD)
    finder.look("cache")
    await rest()
    // More words the same message has: it is still where to go.
    finder.look("cache key")
    await rest()
    expect(leave).not.toHaveBeenCalled()

    find.mockResolvedValue([])
    finder.look("cache keys")
    await rest()
    expect(leave).toHaveBeenCalledTimes(1)

    find.mockResolvedValue([THIRD])
    finder.look("cache")
    await rest()
    finder.stop()
    expect(leave).toHaveBeenCalledTimes(2)
  })

  it("takes no answer to words that were replaced since", async () => {
    const { finder, find, wentTo } = finding()
    const slow = deferred<ConversationFindMatch[]>()
    find.mockReturnValueOnce(slow.promise).mockResolvedValueOnce([THIRD])
    finder.look("one")
    await rest()
    finder.look("two")
    await rest()
    slow.resolve([FIRST, SECOND])
    await rest()
    expect(finder.read().answer).toMatchObject({
      words: "two",
      matches: [THIRD],
    })
    expect(wentTo()).toEqual(["u3"])
  })

  it("forgets everything with the words", async () => {
    const { finder, find, wentTo } = finding()
    const slow = deferred<ConversationFindMatch[]>()
    find.mockReturnValueOnce(slow.promise)
    finder.look("one")
    await rest()
    finder.look("")
    slow.resolve([FIRST])
    await rest()
    expect(finder.read()).toEqual({ words: "", answer: null })
    finder.step(1)
    finder.refresh()
    await rest()
    expect(find).toHaveBeenCalledTimes(1)
    expect(wentTo()).toEqual([])
  })
})

describe("going from one message to the next", () => {
  it("goes around the ends", async () => {
    const { finder, wentTo } = finding(FIRST, SECOND, THIRD)
    finder.look("cache")
    await rest()
    finder.step(1)
    expect(finder.read().answer?.at).toBe(0)
    finder.step(1)
    finder.step(-1)
    finder.step(-1)
    expect(finder.read().answer?.at).toBe(2)
    expect(wentTo()).toEqual(["u3", "u1", "a2", "u1", "u3"])
  })

  it("looks at once for words that still rest, and only once", async () => {
    const { finder, find, wentTo } = finding(FIRST, THIRD)
    finder.look("cache")
    finder.step(1)
    expect(find).toHaveBeenCalledTimes(1)
    finder.step(1)
    await rest()
    expect(find).toHaveBeenCalledTimes(1)
    expect(wentTo()).toEqual(["u3"])
  })

  it("tries again after a failure", async () => {
    const { finder, find, wentTo } = finding(FIRST, THIRD)
    find.mockRejectedValueOnce(new Error("offline"))
    finder.look("cache")
    await rest()
    expect(finder.read().answer).toEqual({
      words: "cache",
      matches: null,
      at: -1,
    })

    finder.step(1)
    expect(finder.read().answer).toBeNull()
    await rest()
    expect(find).toHaveBeenCalledTimes(2)
    expect(wentTo()).toEqual(["u3"])
  })
})

describe("looking again as the conversation goes on", () => {
  it("leaves the reader where they are", async () => {
    const { finder, find, wentTo } = finding(FIRST, SECOND)
    finder.look("cache")
    await rest()
    finder.step(-1)
    find.mockResolvedValue([FIRST, SECOND, THIRD])
    finder.refresh()
    await rest()
    expect(finder.read().answer).toMatchObject({
      matches: [FIRST, SECOND, THIRD],
      at: 0,
    })
    expect(wentTo()).toEqual(["a2", "u1"])
  })

  it("goes to a first match only when asked to", async () => {
    const { finder, find, wentTo } = finding()
    finder.look("cache")
    await rest()
    expect(finder.read().answer?.matches).toEqual([])

    find.mockResolvedValue([THIRD])
    finder.refresh()
    await rest()
    expect(finder.read().answer).toMatchObject({ matches: [THIRD], at: -1 })
    expect(wentTo()).toEqual([])
    finder.step(1)
    expect(wentTo()).toEqual(["u3"])
  })

  it("doesn't look twice for words that still rest", async () => {
    const { finder, find } = finding(FIRST)
    finder.look("cache")
    finder.refresh()
    await rest()
    expect(find).toHaveBeenCalledTimes(1)
  })
})

describe("the transcript that is looked through", () => {
  const CID = -5
  const ROW = 31
  const GONE = { code: "not_found", message: "no such connection" }
  const snapshot = {
    seq: 1,
    turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" as const }],
    items: [userItem("u1", "t1", "Question")],
    session: {},
  }
  const seed = (connectionId: string | null) =>
    seedRuntimeSessions(
      runtimeSession(CID, {
        dbConversationId: ROW,
        transcript: transcriptFromSnapshot(snapshot, connectionId),
      })
    )

  it("is the one that is shown", async () => {
    api.find.mockResolvedValue([FIRST])
    seed(FIXTURE_CONNECTION)
    await findInShown(CID, ROW, "cache")
    seed(null)
    await findInShown(CID, ROW, "cache")
    expect(api.find.mock.calls).toEqual([
      [ROW, "cache", FIXTURE_CONNECTION],
      [ROW, "cache", null],
    ])
  })

  it("is the history once the connection has ended", async () => {
    seed(FIXTURE_CONNECTION)
    api.history.mockResolvedValue(snapshot)
    api.find.mockRejectedValueOnce(GONE).mockResolvedValueOnce([FIRST])
    await expect(findInShown(CID, ROW, "cache")).resolves.toEqual([FIRST])
    expect(api.find.mock.calls).toEqual([
      [ROW, "cache", FIXTURE_CONNECTION],
      [ROW, "cache", null],
    ])
  })

  it("can't be looked through when neither is there", async () => {
    seed(FIXTURE_CONNECTION)
    api.history.mockRejectedValue(new Error("offline"))
    api.find.mockRejectedValue(GONE)
    await expect(findInShown(CID, ROW, "cache")).rejects.toBe(GONE)
    expect(api.find).toHaveBeenCalledTimes(1)
  })

  it("isn't loaded again for any other failure", async () => {
    seed(FIXTURE_CONNECTION)
    const offline = new Error("offline")
    api.find.mockRejectedValue(offline)
    await expect(findInShown(CID, ROW, "cache")).rejects.toBe(offline)
    expect(api.history).not.toHaveBeenCalled()
  })
})
