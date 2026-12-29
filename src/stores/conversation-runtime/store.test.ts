// The runtime store as a thin applier of transcripts: history loads, older
// pages, a stale cursor, optimistic prompts, and the selectors' reference
// stability.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const api = vi.hoisted(() => ({
  getFolderConversation: vi.fn(),
  acpGetPromptOriginal: vi.fn(),
  getConversationTranscript: vi.fn(),
  getConversationTranscriptPage: vi.fn(),
  getConversationTranscriptItems: vi.fn(),
  getTranscriptPage: vi.fn(),
  getTranscriptItems: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  getFolderConversation: api.getFolderConversation,
  acpGetPromptOriginal: api.acpGetPromptOriginal,
}))
vi.mock("@/lib/api/history-transcript", () => ({
  getConversationTranscript: api.getConversationTranscript,
  getConversationTranscriptPage: api.getConversationTranscriptPage,
  getConversationTranscriptItems: api.getConversationTranscriptItems,
}))
vi.mock("@/lib/api/transcript", () => ({
  getTranscriptPage: api.getTranscriptPage,
  getTranscriptItems: api.getTranscriptItems,
}))

import {
  TRANSCRIPT_PAGE_TURNS,
  type AgentEvent,
  type AgentRequest,
  type Item,
  type TranscriptItems,
  type TranscriptPage,
  type TranscriptSnapshot,
} from "@/lib/agent-contract"
import type { MessageTurn } from "@/lib/types"
import {
  EMPTY_TIMELINE_VIEW,
  OPTIMISTIC_KEY_PREFIX,
  holdRuntimeSession,
  resetConversationRuntimeStore,
  selectConversationIdByConnection,
  selectHasOlder,
  selectOpenRequests,
  selectSessionView,
  selectTimelineView,
  selectTranscriptItem,
  setLiveTranscriptDriver,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import type { ComingSwitch } from "@/stores/conversation-runtime/shape"
import { knowsSeveralAgents } from "@/stores/conversation-runtime/transcript"

const CID = 42
const CONN = "conn-1"

const store = () => useConversationRuntimeStore.getState()
const actions = () => store().actions
const session = () => store().byConversationId.get(CID)

function user(id: string, turn: string, opId?: string): Item {
  return {
    id,
    turn_id: turn,
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text: "fix it" }],
    ...(opId ? { op_id: opId } : {}),
  }
}

function reply(id: string, turn: string, words: string): Item {
  return {
    id,
    turn_id: turn,
    status: "in_progress",
    type: "assistant_text",
    text: words,
  }
}

/** An item read back whole. */
function whole(id: string, turn: string, words: string): Item {
  return { ...reply(id, turn, words), status: "completed" }
}

function approval(id: string): AgentRequest {
  return {
    request_id: id,
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run?",
    options: [{ option_id: "allow", label: "Allow" }],
  }
}

/** Two finished turns, a cursor to the 118 before them. */
function tail(overrides: Partial<TranscriptSnapshot> = {}): TranscriptSnapshot {
  return {
    seq: 10,
    turns: [
      { turn_id: "t119", attempt: 1, stop_reason: "end_turn" },
      { turn_id: "t120", attempt: 1, stop_reason: "end_turn" },
    ],
    items: [
      user("u119", "t119"),
      { ...reply("a119", "t119", "one"), status: "completed" },
      user("u120", "t120"),
      { ...reply("a120", "t120", "two"), status: "completed" },
    ],
    session: { title: "Fix" },
    older: { before: 118, prefix_hash: "h118" },
    ...overrides,
  }
}

function page(before: number | null): TranscriptPage {
  return {
    seq: 10,
    turns: [{ turn_id: "t118", attempt: 1, stop_reason: "end_turn" }],
    items: [user("u118", "t118"), reply("a118", "t118", "zero")],
    ...(before === null
      ? {}
      : { older: { before, prefix_hash: `h${before}` } }),
  }
}

function prompt(id: string): MessageTurn {
  return {
    id,
    role: "user",
    blocks: [{ type: "text", text: "fix it" }],
    timestamp: "2026-12-21T10:00:00Z",
  }
}

function textOfItem(id: string): string | null {
  const item = selectTranscriptItem(store(), CID, id)
  return item && "text" in item && typeof item.text === "string"
    ? item.text
    : null
}

function showLive(snapshot: TranscriptSnapshot = tail()) {
  actions().setTranscript(CID, transcriptFromSnapshot(snapshot, CONN))
}

function apply(seq: number, event: AgentEvent, connectionId = CONN) {
  actions().applyAgentEvents(CID, connectionId, [{ seq, event }])
}

beforeEach(() => {
  for (const mock of Object.values(api)) mock.mockReset()
})

afterEach(() => {
  setLiveTranscriptDriver(null)
  resetConversationRuntimeStore()
})

describe("a conversation of several agents", () => {
  const on = (instance: string, items = tail().items) =>
    showLive(tail({ session: { instance }, items }))

  it("is still known as one when a snapshot shows its last part only", () => {
    on("claude_code", [
      {
        id: "s2:move:2",
        status: "completed",
        type: "segment_boundary",
        from_instance: "codex",
        to_instance: "claude_code",
        method: "resume_with_handoff",
        reason: "manual",
      },
      user("u120", "t120"),
    ])
    on("claude_code")
    on("claude_code")
    expect(knowsSeveralAgents(session()!)).toBe(true)
  })

  it("isn't one for a change of the source", () => {
    on("claude_code")
    on("claude_code@work")
    expect(knowsSeveralAgents(session()!)).toBe(false)
  })
})

describe("history transcripts", () => {
  it("loads a conversation's transcript when no connection follows it", async () => {
    api.getConversationTranscript.mockResolvedValue(tail())
    await actions().loadTranscript(CID)
    // Over a bad network it is asked for again, not given up on.
    expect(api.getConversationTranscript).toHaveBeenCalledWith(
      CID,
      expect.objectContaining({ untilAnswered: true })
    )
    const t = session()!.transcript!
    expect(t.connectionId).toBeNull()
    expect(t.items.map((item) => item.id)).toEqual([
      "u119",
      "a119",
      "u120",
      "a120",
    ])
    expect(session()!.transcriptLoading).toBe(false)
    expect(selectHasOlder(store(), CID)).toBe(true)
  })

  it("records a failed load", async () => {
    api.getConversationTranscript.mockRejectedValue(new Error("gone"))
    await actions().loadTranscript(CID)
    expect(session()!.transcript).toBeNull()
    expect(session()!.transcriptLoading).toBe(false)
    expect(session()!.transcriptError).toEqual({
      unsupported: false,
      message: "gone",
    })
  })

  it.each([
    [501, "network_error", "Remote returned HTTP 501 Not Implemented", true],
    [404, "network_error", "Remote returned HTTP 404 Not Found", true],
    // The conversation is missing, not the command.
    [404, "not_found", "Conversation 42 not found", false],
    [502, "network_error", "Remote returned HTTP 502 Bad Gateway", false],
  ])(
    "tells a host without the command from another failure (%i, %s)",
    async (_status, code, message, unsupported) => {
      api.getConversationTranscript.mockRejectedValue({ code, message })
      await actions().loadTranscript(CID)
      expect(session()!.transcriptError).toEqual({ unsupported, message })
    }
  )

  it("asks for the transcript again with a row that failed", async () => {
    api.getFolderConversation.mockRejectedValue(new Error("down"))
    api.getConversationTranscript.mockRejectedValueOnce(new Error("down"))
    actions().fetchDetail(CID)
    await vi.waitFor(() =>
      expect(session()!.transcriptError?.message).toBe("down")
    )
    api.getConversationTranscript.mockResolvedValue(tail())
    actions().fetchDetail(CID)
    expect(session()!.transcriptLoading).toBe(true)
    await vi.waitFor(() => expect(session()!.transcript).not.toBeNull())
    expect(session()!.transcriptError).toBeNull()
  })

  it("asks the live connection to reload when one follows the conversation", async () => {
    const reload = vi.fn(async () => null)
    setLiveTranscriptDriver({ connectionOf: () => CONN, reload })
    await actions().loadTranscript(CID)
    expect(reload).toHaveBeenCalledWith(CONN)
    expect(api.getConversationTranscript).not.toHaveBeenCalled()
  })

  it("lets a live snapshot win over a history load still out", async () => {
    let answer: (snapshot: TranscriptSnapshot) => void = () => {}
    api.getConversationTranscript.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadTranscript(CID)
    showLive()
    answer(tail({ seq: 1, items: [] }))
    await load
    expect(session()!.transcript!.connectionId).toBe(CONN)
  })

  it("shows the history until the live snapshot replaces it", async () => {
    let answer: (snapshot: TranscriptSnapshot) => void = () => {}
    api.getConversationTranscript.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadTranscript(CID)
    // It connects while the history is on its way.
    setLiveTranscriptDriver({
      connectionOf: () => CONN,
      reload: vi.fn(async () => null),
    })
    answer(tail())
    await load
    expect(session()!.transcript!.connectionId).toBeNull()
    expect(selectTimelineView(store(), CID)).toHaveLength(2)
    expect(session()!.transcriptLoading).toBe(false)
    showLive()
    expect(session()!.transcript!.connectionId).toBe(CONN)
  })

  it("keeps a live transcript when a history asked for meanwhile lands", async () => {
    showLive()
    // Read as history while the connection was down, which is back by now.
    let answer: (snapshot: TranscriptSnapshot) => void = () => {}
    api.getConversationTranscript.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadTranscript(CID)
    setLiveTranscriptDriver({
      connectionOf: () => CONN,
      reload: vi.fn(async () => null),
    })
    answer(tail({ seq: 1, items: [] }))
    await load
    expect(session()!.transcript!.connectionId).toBe(CONN)
    expect(session()!.transcriptLoading).toBe(false)
  })

  it("ends a load nobody waits for any more", () => {
    const row = () => api.getFolderConversation.mock.lastCall![2].signal
    const transcript = () =>
      api.getConversationTranscript.mock.lastCall![1].signal
    api.getFolderConversation.mockReturnValue(new Promise(() => {}))
    api.getConversationTranscript.mockReturnValue(new Promise(() => {}))

    void actions().refetchDetail(CID)
    const first = [row(), transcript()]
    void actions().refetchDetail(CID)
    const second = [row(), transcript()]
    expect(first.map((signal) => signal.aborted)).toEqual([true, true])
    expect(second.map((signal) => signal.aborted)).toEqual([false, false])

    actions().removeConversation(CID)
    expect(second.map((signal) => signal.aborted)).toEqual([true, true])
  })
})

describe("a live snapshot on its way", () => {
  /** A connection whose snapshot the test lets land or fail. */
  function follow() {
    let settle: () => void = () => {}
    setLiveTranscriptDriver({
      connectionOf: () => CONN,
      reload: () =>
        new Promise<null>((resolve) => {
          settle = () => resolve(null)
        }),
    })
    return () => settle()
  }

  it("is loading until it lands", async () => {
    const settle = follow()
    const load = actions().loadTranscript(CID)
    expect(session()!.transcriptLoading).toBe(true)
    showLive()
    settle()
    await load
    expect(session()!.transcriptLoading).toBe(false)
    expect(session()!.transcriptError).toBeNull()
  })

  it("says why it failed", async () => {
    const settle = follow()
    const load = actions().loadTranscript(CID)
    actions().liveTranscriptFailed(CID, new Error("gone"))
    settle()
    await load
    expect(session()!.transcriptLoading).toBe(false)
    expect(session()!.transcriptError?.message).toBe("gone")
  })

  it("is no longer loading when its connection ends first", async () => {
    const settle = follow()
    const load = actions().loadTranscript(CID)
    settle()
    await load
    expect(session()!.transcriptLoading).toBe(false)
  })

  it("leaves the word to a history still on its way", async () => {
    let answer: (snapshot: TranscriptSnapshot) => void = () => {}
    api.getConversationTranscript.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadTranscript(CID)
    actions().liveTranscriptFailed(CID, new Error("gone"))
    expect(session()!.transcriptLoading).toBe(true)
    expect(session()!.transcriptError).toBeNull()
    answer(tail())
    await load
    // Nor does a failure take away what is shown.
    actions().liveTranscriptFailed(CID, new Error("gone"))
    expect(session()!.transcript).not.toBeNull()
    expect(session()!.transcriptError).toBeNull()
  })

  it("matters to a draft only on a host that is too old", () => {
    const DRAFT = -7
    actions().appendOptimisticTurn(DRAFT, prompt("msg-1"), "token-1")
    const failure = () => store().byConversationId.get(DRAFT)!.transcriptError
    actions().liveTranscriptFailed(DRAFT, new Error("gone"))
    expect(failure()).toBeNull()
    actions().liveTranscriptFailed(DRAFT, {
      code: "network_error",
      message: "Remote returned HTTP 501 Not Implemented",
    })
    expect(failure()?.unsupported).toBe(true)
  })
})

describe("reading a conversation again", () => {
  const row = { summary: { id: CID, external_id: null } }

  /** A conversation with its row read and its messages on screen. */
  async function shown() {
    api.getFolderConversation.mockResolvedValueOnce(row)
    api.getConversationTranscript.mockResolvedValueOnce(tail())
    expect(await actions().refetchDetail(CID)).toBeNull()
  }

  it("says that the live snapshot failed, and keeps the messages", async () => {
    await shown()
    showLive()
    const before = session()!.transcript
    setLiveTranscriptDriver({
      connectionOf: () => CONN,
      reload: async () => ({ error: new Error("gone") }),
    })
    api.getFolderConversation.mockResolvedValue(row)
    expect(await actions().refetchDetail(CID)).toEqual({
      unsupported: false,
      message: "gone",
    })
    expect(session()!.transcript).toBe(before)
    expect(session()!.transcriptLoading).toBe(false)
  })

  it("says that the history failed, and keeps the messages", async () => {
    await shown()
    const before = session()!.transcript
    api.getFolderConversation.mockResolvedValue(row)
    api.getConversationTranscript.mockRejectedValue(new Error("gone"))
    expect(await actions().refetchDetail(CID)).toEqual({
      unsupported: false,
      message: "gone",
    })
    expect(session()!.transcript).toBe(before)
  })

  it("says that the row failed, and goes on with the one it has", async () => {
    await shown()
    const before = session()!.detail
    api.getFolderConversation.mockRejectedValue(new Error("down"))
    api.getConversationTranscript.mockResolvedValue(tail())
    expect(await actions().refetchDetail(CID)).toEqual({
      unsupported: false,
      message: "down",
    })
    expect(session()!.detail).toBe(before)
    // Which would keep the conversation from connecting.
    expect(session()!.detailError).toBeNull()
    expect(session()!.detailLoading).toBe(false)
  })

  it("leaves the word to the load that superseded it", async () => {
    api.getFolderConversation.mockResolvedValue(row)
    let fail: (error: Error) => void = () => {}
    api.getConversationTranscript.mockReturnValueOnce(
      new Promise((_, reject) => {
        fail = reject
      })
    )
    const first = actions().refetchDetail(CID)
    api.getConversationTranscript.mockResolvedValueOnce(tail())
    const second = actions().refetchDetail(CID)
    fail(new Error("gone"))
    expect(await first).toBe("cancelled")
    expect(await second).toBeNull()
    expect(session()!.transcript).not.toBeNull()
  })

  it("tells a live snapshot that never came from one that landed", async () => {
    await shown()
    showLive()
    const before = session()!.transcript
    setLiveTranscriptDriver({
      connectionOf: () => CONN,
      reload: async () => "cancelled",
    })
    api.getFolderConversation.mockResolvedValue(row)
    expect(await actions().refetchDetail(CID)).toBe("cancelled")
    expect(session()!.transcript).toBe(before)
    expect(session()!.transcriptLoading).toBe(false)

    // The row's failure is still told.
    api.getFolderConversation.mockRejectedValue(new Error("down"))
    expect(await actions().refetchDetail(CID)).toEqual({
      unsupported: false,
      message: "down",
    })
  })
})

describe("older pages", () => {
  it("prepends a history page and bumps the prepend epoch", async () => {
    api.getConversationTranscript.mockResolvedValue(tail())
    await actions().loadTranscript(CID)
    api.getConversationTranscriptPage.mockResolvedValue(page(117))
    await actions().loadOlderTurns(CID)
    // As many turns as a first load has: the backend says how many.
    expect(api.getConversationTranscriptPage).toHaveBeenCalledWith(
      CID,
      { before: 118, prefix_hash: "h118" },
      undefined
    )
    const s = session()!
    expect(s.transcript!.items[0].id).toBe("u118")
    expect(s.transcript!.older).toEqual({ before: 117, prefix_hash: "h117" })
    expect(s.olderTurnsPrependEpoch).toBe(1)
    expect(s.loadingOlderTurns).toBe(false)
  })

  it("reads a live page from the connection", async () => {
    showLive()
    api.getTranscriptPage.mockResolvedValue(page(null))
    await actions().loadOlderTurns(CID)
    expect(api.getTranscriptPage).toHaveBeenCalledWith(
      CONN,
      { before: 118, prefix_hash: "h118" },
      undefined
    )
    expect(selectHasOlder(store(), CID)).toBe(false)
  })

  it("asks once while a page is in flight", async () => {
    showLive()
    let answer: (p: TranscriptPage) => void = () => {}
    api.getTranscriptPage.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const first = actions().loadOlderTurns(CID)
    const second = actions().loadOlderTurns(CID)
    expect(session()!.loadingOlderTurns).toBe(true)
    answer(page(117))
    await Promise.all([first, second])
    expect(api.getTranscriptPage).toHaveBeenCalledTimes(1)
  })

  it("reloads the snapshot on a stale cursor", async () => {
    const reload = vi.fn(async () => null)
    setLiveTranscriptDriver({ connectionOf: () => CONN, reload })
    showLive()
    api.getTranscriptPage.mockRejectedValue(new Error("stale cursor"))
    await actions().loadOlderTurns(CID)
    expect(reload).toHaveBeenCalledWith(CONN)
    expect(session()!.loadingOlderTurns).toBe(false)
  })

  it("reloads a history transcript on a stale cursor", async () => {
    api.getConversationTranscript.mockResolvedValue(tail())
    await actions().loadTranscript(CID)
    api.getConversationTranscriptPage.mockRejectedValue(
      new Error("stale cursor")
    )
    await actions().loadOlderTurns(CID)
    expect(api.getConversationTranscript).toHaveBeenCalledTimes(2)
  })

  it("drops a page a newer snapshot superseded", async () => {
    showLive()
    let answer: (p: TranscriptPage) => void = () => {}
    api.getTranscriptPage.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadOlderTurns(CID)
    showLive(tail({ older: { before: 200, prefix_hash: "other" } }))
    answer(page(117))
    await load
    expect(session()!.transcript!.items[0].id).toBe("u119")
    expect(session()!.olderTurnsPrependEpoch).toBe(0)
  })

  it("leaves a removed conversation removed when its page comes in", async () => {
    const reload = vi.fn(async () => null)
    setLiveTranscriptDriver({ connectionOf: () => CONN, reload })
    showLive()
    let answer: (p: TranscriptPage) => void = () => {}
    api.getTranscriptPage.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const load = actions().loadOlderTurns(CID)
    actions().removeConversation(CID)
    answer(page(117))
    await load
    expect(session()).toBeUndefined()

    // Nor when the page fails: no reload brings it back.
    showLive()
    let fail: (error: Error) => void = () => {}
    api.getTranscriptPage.mockReturnValueOnce(
      new Promise((_, reject) => {
        fail = reject
      })
    )
    const failing = actions().loadOlderTurns(CID)
    actions().removeConversation(CID)
    fail(new Error("stale cursor"))
    await failing
    expect(session()).toBeUndefined()
    expect(reload).not.toHaveBeenCalled()
  })

  it("does not reload for a failed page a newer snapshot superseded", async () => {
    const reload = vi.fn(async () => null)
    setLiveTranscriptDriver({ connectionOf: () => CONN, reload })
    showLive()
    let fail: (error: Error) => void = () => {}
    api.getTranscriptPage.mockReturnValueOnce(
      new Promise((_, reject) => {
        fail = reject
      })
    )
    const load = actions().loadOlderTurns(CID)
    showLive(tail({ older: { before: 200, prefix_hash: "other" } }))
    fail(new Error("stale cursor"))
    await load
    expect(reload).not.toHaveBeenCalled()
    expect(session()!.transcript!.older).toEqual({
      before: 200,
      prefix_hash: "other",
    })
  })

  it("pages again after a snapshot superseded the page in flight", async () => {
    showLive()
    api.getTranscriptPage.mockReturnValueOnce(new Promise(() => {}))
    void actions().loadOlderTurns(CID)
    expect(session()!.loadingOlderTurns).toBe(true)

    // A fresh snapshot replaces the transcript: the page is settled with it.
    showLive()
    expect(session()!.loadingOlderTurns).toBe(false)

    // Paging resumes: a new request goes out and its page goes in.
    api.getTranscriptPage.mockResolvedValueOnce(page(117))
    await actions().loadOlderTurns(CID)
    expect(api.getTranscriptPage).toHaveBeenCalledTimes(2)
    const s = session()!
    expect(s.transcript!.items[0].id).toBe("u118")
    expect(s.transcript!.older).toEqual({ before: 117, prefix_hash: "h117" })
    expect(s.olderTurnsPrependEpoch).toBe(1)
    expect(s.loadingOlderTurns).toBe(false)
  })

  it("pages again after a history reload superseded the page in flight", async () => {
    api.getConversationTranscript.mockResolvedValue(tail())
    await actions().loadTranscript(CID)
    let answer: (p: TranscriptPage) => void = () => {}
    api.getConversationTranscriptPage.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const stale = actions().loadOlderTurns(CID)
    expect(session()!.loadingOlderTurns).toBe(true)

    await actions().loadTranscript(CID)
    expect(session()!.loadingOlderTurns).toBe(false)
    // The stale page lands nowhere, and leaves the flag alone.
    answer(page(50))
    await stale
    expect(session()!.transcript!.items[0].id).toBe("u119")
    expect(session()!.loadingOlderTurns).toBe(false)

    api.getConversationTranscriptPage.mockResolvedValueOnce(page(117))
    await actions().loadOlderTurns(CID)
    expect(api.getConversationTranscriptPage).toHaveBeenCalledTimes(2)
    expect(session()!.transcript!.items[0].id).toBe("u118")
    expect(session()!.olderTurnsPrependEpoch).toBe(1)
  })

  it("pages in through a turn index", async () => {
    showLive()
    api.getTranscriptPage.mockResolvedValue(page(50))
    await expect(actions().loadOlderTurnsThrough(CID, 60)).resolves.toBe(true)
    expect(api.getTranscriptPage).toHaveBeenCalledWith(
      CONN,
      { before: 118, prefix_hash: "h118" },
      TRANSCRIPT_PAGE_TURNS
    )
    // Already loaded.
    await expect(actions().loadOlderTurnsThrough(CID, 100)).resolves.toBe(true)
    expect(api.getTranscriptPage).toHaveBeenCalledTimes(1)
  })
})

describe("a reader far back", () => {
  const above: TranscriptPage = {
    ...page(117),
    items: [user("u118", "t118"), whole("a118", "t118", "zero")],
    trimmed: ["a118"],
  }
  const loaded = () => session()!.transcript!.items.map((item) => item.id)
  const latest = tail().items!.map((item) => item.id)

  /** Has the history, and a page above it. */
  async function readsBack(older = above) {
    api.getConversationTranscript.mockResolvedValue(tail())
    api.getConversationTranscriptPage.mockResolvedValue(older)
    await actions().loadTranscript(CID)
    await actions().loadOlderTurns(CID)
    expect(loaded()).toEqual(["u118", "a118", ...latest])
  }

  it("keeps the turns there when the agent comes up", async () => {
    await readsBack()
    const live = transcriptFromSnapshot(tail({ seq: 3 }), CONN)
    actions().setTranscript(CID, live)
    const t = session()!.transcript!
    expect(loaded()).toEqual(["u118", "a118", ...latest])
    expect(t.turns.map((turn) => turn.turn_id)).toEqual([
      "t118",
      "t119",
      "t120",
    ])
    expect(t).toMatchObject({ connectionId: CONN, seq: 3, older: above.older })
    expect([...t.trimmed]).toEqual(["a118"])
    // Still the snapshot the connection goes on from.
    expect(t.loaded).toBe(live.loaded)
  })

  it("keeps them when the connection has ended", async () => {
    // The turns it ran have other ids in the history.
    const ran = (turn: string) => turn.replace("t", "live-")
    const history = tail()
    showLive({
      ...history,
      turns: history.turns!.map((turn) => ({
        ...turn,
        turn_id: ran(turn.turn_id),
      })),
      items: history.items!.map((item) => ({
        ...item,
        turn_id: ran(item.turn_id!),
      })),
    })
    api.getTranscriptPage.mockResolvedValue(above)
    await actions().loadOlderTurns(CID)
    api.getConversationTranscript.mockResolvedValue(history)
    await actions().loadTranscript(CID)
    expect(session()!.transcript!.connectionId).toBeNull()
    expect(loaded()).toEqual(["u118", "a118", ...latest])
  })

  it("has the latest turns alone where the two don't line up", async () => {
    await readsBack()
    showLive(tail({ older: { before: 119, prefix_hash: "h119" } }))
    expect(loaded()).toEqual(latest)
  })

  it("has the latest turns alone where one above may have changed", async () => {
    // Its reply was still being written.
    await readsBack(page(117))
    showLive()
    expect(loaded()).toEqual(latest)
  })

  it("has the latest turns alone once the same history is read again", async () => {
    await readsBack()
    await actions().loadTranscript(CID)
    expect(loaded()).toEqual(latest)
  })
})

describe("live events", () => {
  it("apply on top of the connection's transcript only", () => {
    showLive()
    apply(11, { type: "item.upsert", item: reply("x", "t120", "late") })
    apply(12, { type: "item.upsert", item: reply("y", "t120", "") }, "other")
    expect(selectTranscriptItem(store(), CID, "x")).not.toBeNull()
    expect(selectTranscriptItem(store(), CID, "y")).toBeNull()
  })

  it("reads an out-of-step item whole again", async () => {
    showLive()
    apply(11, { type: "item.upsert", item: reply("x", "t120", "abc") })
    const whole = reply("x", "t120", "abcdef")
    api.getTranscriptItems.mockResolvedValue({ items: [whole] })
    apply(12, {
      type: "item.append_text",
      item_id: "x",
      channel: "text",
      from: 1,
      text: "zzz",
    })
    await vi.waitFor(() =>
      expect(selectTranscriptItem(store(), CID, "x")).toBe(whole)
    )
    expect(api.getTranscriptItems).toHaveBeenCalledWith(CONN, ["x"])
    expect(session()!.transcript!.resync.has("x")).toBe(false)
  })

  it("drops an item read the item outran, reading again while still out of step", async () => {
    showLive()
    apply(11, { type: "item.upsert", item: reply("x", "t120", "abc") })
    const reads: ((item: Item) => void)[] = []
    api.getTranscriptItems.mockImplementation(
      () =>
        new Promise<TranscriptItems>((resolve) => {
          reads.push((item) => resolve({ items: [item] }))
        })
    )
    const outOfStep = (seq: number) =>
      apply(seq, {
        type: "item.append_text",
        item_id: "x",
        channel: "text",
        from: 1,
        text: "zzz",
      })

    // A newer upsert lands while the read is out: the late answer is dropped.
    outOfStep(12)
    await vi.waitFor(() => expect(reads).toHaveLength(1))
    const newer = reply("x", "t120", "abc, newer")
    apply(13, { type: "item.upsert", item: newer })
    reads[0](reply("x", "t120", "abc, older"))
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(api.getTranscriptItems).toHaveBeenCalledTimes(1)
    expect(selectTranscriptItem(store(), CID, "x")).toBe(newer)

    // A close lands while the read is out but the item is still out of step:
    // read again, and the second answer goes in.
    outOfStep(14)
    await vi.waitFor(() => expect(reads).toHaveLength(2))
    apply(15, { type: "item.close", item_id: "x", status: "completed" })
    reads[1](reply("x", "t120", "abc, before the close"))
    await vi.waitFor(() => expect(reads).toHaveLength(3))
    const whole = { ...reply("x", "t120", "abc, whole"), status: "completed" }
    reads[2](whole as Item)
    await vi.waitFor(() =>
      expect(selectTranscriptItem(store(), CID, "x")).toBe(whole)
    )
    expect(session()!.transcript!.resync.has("x")).toBe(false)
  })

  it("drops an item read a new snapshot superseded", async () => {
    showLive(tail({ trimmed: ["a119"] }))
    let answer: (answer: TranscriptItems) => void = () => {}
    api.getTranscriptItems.mockReturnValueOnce(
      new Promise<TranscriptItems>((resolve) => {
        answer = resolve
      })
    )
    const read = actions().expandItems(CID, ["a119"])
    await vi.waitFor(() =>
      expect(api.getTranscriptItems).toHaveBeenCalledTimes(1)
    )
    const fresh = tail({ seq: 20 })
    showLive(fresh)
    answer({ items: [whole("a119", "t119", "stale")] })
    await read
    expect(textOfItem("a119")).toBe("one")
    expect(api.getTranscriptItems).toHaveBeenCalledTimes(1)
  })

  it("reads trimmed items an answer at a time, each one update", async () => {
    const all = ["u119", "a119", "u120", "a120"]
    showLive(tail({ trimmed: all }))
    api.getTranscriptItems.mockImplementation(
      async (_connection: string, ids: string[]) => ({
        items: ids.slice(0, 2).map((id) => whole(id, "t119", `${id}, whole`)),
        rest: ids.slice(2),
      })
    )
    let updates = 0
    const stop = useConversationRuntimeStore.subscribe(() => {
      updates += 1
    })
    // Three groups drawn together, one of them twice.
    const read = actions().expandItems(CID, ["a119"])
    void actions().expandItems(CID, ["u119", "a120"])
    void actions().expandItems(CID, ["u120", "a119"])
    await read
    stop()
    // The last of the transcript first, and none of them twice.
    expect(api.getTranscriptItems.mock.calls).toEqual([
      [CONN, ["a120", "u120", "a119", "u119"]],
      [CONN, ["a119", "u119"]],
    ])
    expect(updates).toBe(2)
    expect(session()!.transcript!.trimmed.size).toBe(0)
    for (const id of all) expect(textOfItem(id)).toBe(`${id}, whole`)
  })

  it("asks once for an item that isn't there any more", async () => {
    showLive(tail({ trimmed: ["a119", "a120"] }))
    api.getTranscriptItems.mockResolvedValue({
      items: [whole("a120", "t120", "two, whole")],
    })
    await actions().expandItems(CID, ["a119", "a120"])
    expect(api.getTranscriptItems).toHaveBeenCalledTimes(1)
    expect(textOfItem("a120")).toBe("two, whole")
    expect(textOfItem("a119")).toBe("one")
  })

  it("reads a trimmed item of a conversation no agent runs from its history", async () => {
    api.getConversationTranscript.mockResolvedValue(tail({ trimmed: ["a119"] }))
    await actions().loadTranscript(CID)
    api.getConversationTranscriptItems.mockResolvedValue({
      items: [whole("a119", "t119", "one, whole")],
    })
    await actions().expandItems(CID, ["a119"])
    expect(api.getConversationTranscriptItems).toHaveBeenCalledWith(CID, [
      "a119",
    ])
    expect(api.getTranscriptItems).not.toHaveBeenCalled()
    expect(textOfItem("a119")).toBe("one, whole")
  })

  it("reads a trimmed item from the history once its connection has ended", async () => {
    showLive(tail({ trimmed: ["a119"] }))
    const shown = session()!.transcript!
    api.getTranscriptItems.mockRejectedValue({
      code: "not_found",
      message: `connection ${CONN} has ended`,
    })
    api.getConversationTranscriptItems.mockResolvedValue({
      items: [whole("a119", "t119", "one, whole")],
    })
    await actions().expandItems(CID, ["a119"])
    expect(textOfItem("a119")).toBe("one, whole")
    // In place: the rest of what is shown stays.
    expect(session()!.transcript!.items[0]).toBe(shown.items[0])
    expect(session()!.transcript!.connectionId).toBe(CONN)

    // Any other failure is no word on the connection.
    showLive(tail({ trimmed: ["a119"] }))
    api.getTranscriptItems.mockRejectedValue(new Error("offline"))
    const failed = vi.spyOn(console, "error").mockImplementation(() => {})
    await actions().expandItems(CID, ["a119"])
    failed.mockRestore()
    expect(api.getConversationTranscriptItems).toHaveBeenCalledTimes(1)
    expect(textOfItem("a119")).toBe("one")
  })

  it("cuts the transcript at a rewound turn ahead of the event", () => {
    showLive()
    expect(actions().truncateAtTurn(CID, "u120")).toBe(true)
    expect(session()!.transcript!.items.map((item) => item.id)).toEqual([
      "u119",
      "a119",
    ])
    expect(actions().truncateAtTurn(CID, "missing")).toBe(false)
  })

  it("takes one message back, and nothing after it", () => {
    showLive(
      tail({
        items: [
          user("u119", "t119", "msg-1"),
          user("u120", "t120", "msg-2"),
          reply("a120", "t120", "two"),
        ],
      })
    )
    actions().retractPrompt(CID, "msg-1")
    actions().retractPrompt(CID, "missing")
    expect(session()!.transcript!.items.map((item) => item.id)).toEqual([
      "u120",
      "a120",
    ])
  })
})

describe("optimistic prompts", () => {
  it("stays until the user_message carrying its op_id arrives", () => {
    showLive()
    actions().appendOptimisticTurn(CID, prompt("msg-1"), "token-1")
    expect(session()!.syncState).toBe("awaiting_persist")

    // Same text, other dispatch: not this prompt.
    apply(11, { type: "item.upsert", item: user("u-other", "t120", "msg-9") })
    expect(session()!.optimisticTurns).toHaveLength(1)
    // No op_id at all (a peer's prompt): not this prompt either.
    apply(12, { type: "item.upsert", item: user("u-peer", "t120") })
    expect(session()!.optimisticTurns).toHaveLength(1)

    apply(13, { type: "turn.started", turn_id: "t121", attempt: 1 })
    apply(14, { type: "item.upsert", item: user("u121", "t121", "msg-1") })
    expect(session()!.optimisticTurns).toEqual([])
    expect(session()!.syncState).toBe("idle")
  })

  it("drops a prompt a fresh snapshot already holds", () => {
    actions().appendOptimisticTurn(CID, prompt("msg-1"), "token-1")
    showLive(
      tail({
        items: [...(tail().items ?? []), user("u121", "t120", "msg-1")],
      })
    )
    expect(session()!.optimisticTurns).toEqual([])
  })

  it("shows as a pending user_message, above a turn that started for it", () => {
    showLive()
    actions().appendOptimisticTurn(CID, prompt("msg-1"), "token-1")
    apply(11, { type: "turn.started", turn_id: "t121", attempt: 1 })
    const view = selectTimelineView(store(), CID)
    expect(view.map((turn) => turn.key)).toEqual([
      "t119",
      "t120",
      `${OPTIMISTIC_KEY_PREFIX}msg-1`,
      "t121",
    ])
    const pending = view[2].items[0]
    expect(pending).toMatchObject({
      type: "user_message",
      op_id: "msg-1",
      status: "pending",
    })
    expect(view[3].live).toBe(true)
  })

  describe("that take the conversation to another agent", () => {
    const coming: ComingSwitch = {
      from: "codex",
      to: "claude_code",
      method: "fresh_with_handoff",
      model: null,
    }
    const boundary = (to = "claude_code@work", seq = 1): Item => ({
      id: `s1:move:${seq}`,
      status: "completed",
      type: "segment_boundary",
      from_instance: "codex",
      to_instance: to,
      method: "fresh_with_handoff",
      reason: "manual",
    })
    const send = () =>
      actions().appendOptimisticTurn(
        CID,
        { ...prompt("msg-1"), coming },
        "token-1"
      )
    const lastView = () => selectTimelineView(store(), CID).slice(-1)[0]

    it("say so at once, until the transcript does", () => {
      showLive()
      send()
      expect(lastView()).toMatchObject({
        key: `${OPTIMISTIC_KEY_PREFIX}msg-1`,
        coming,
      })
      // The agent before goes on being read: nothing changes.
      apply(11, { type: "session.patch", patch: { title: "Fixed" } })
      expect(lastView().coming).toBe(coming)

      // The transcript it goes on with, which has the switch.
      showLive(tail({ items: [...(tail().items ?? []), boundary()] }))
      expect(session()!.optimisticTurns).toHaveLength(1)
      expect(lastView().key).toBe(`${OPTIMISTIC_KEY_PREFIX}msg-1`)
      expect(lastView().coming).toBeUndefined()

      apply(11, { type: "item.upsert", item: user("u121", "t120", "msg-1") })
      expect(session()!.optimisticTurns).toEqual([])
    })

    it("give way to one to an agent picked meanwhile", () => {
      showLive()
      send()
      showLive(tail({ items: [...(tail().items ?? []), boundary("pi")] }))
      expect(lastView().key).toBe(`${OPTIMISTIC_KEY_PREFIX}msg-1`)
      expect(lastView().coming).toBeUndefined()
    })

    it("aren't taken for a switch made before", () => {
      showLive(
        tail({
          items: [boundary(), ...(tail().items ?? []), boundary("codex", 2)],
        })
      )
      send()
      expect(lastView().coming).toBe(coming)
      showLive(tail({ items: [boundary(), ...(tail().items ?? [])] }))
      expect(lastView().coming).toBe(coming)
    })

    it("take it with them when they didn't go", () => {
      showLive()
      send()
      actions().removeOptimisticTurn(CID, "msg-1")
      expect(selectTimelineView(store(), CID).map(({ key }) => key)).toEqual([
        "t119",
        "t120",
      ])
    })
  })
})

describe("holds", () => {
  it("keep a held session through a removal until the last hold goes", async () => {
    showLive(tail({ open_requests: [approval("r1")] }))
    const card = holdRuntimeSession(CID)
    const dialog = holdRuntimeSession(CID)

    // The dialog's view closes: its hold goes and it asks for the removal.
    dialog()
    dialog()
    actions().removeConversation(CID)
    expect(selectOpenRequests(store(), CID)).toEqual([approval("r1")])

    // The last hold goes: removed a task later.
    card()
    expect(session()).toBeDefined()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(session()).toBeUndefined()
  })

  it("leave a session in place when no removal was asked for", async () => {
    showLive()
    const release = holdRuntimeSession(CID)
    release()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(session()).toBeDefined()
    // Unheld, a removal is immediate.
    actions().removeConversation(CID)
    expect(session()).toBeUndefined()
  })
})

describe("selectors", () => {
  it("return stable empties for an unknown conversation", () => {
    expect(selectTimelineView(store(), 999)).toBe(EMPTY_TIMELINE_VIEW)
    expect(selectOpenRequests(store(), 999)).toBe(
      selectOpenRequests(store(), 998)
    )
    expect(selectSessionView(store(), 999)).toBeNull()
    expect(selectTranscriptItem(store(), 999, "x")).toBeNull()
    expect(selectHasOlder(store(), 999)).toBe(false)
  })

  it("keep the timeline view while nothing it shows changed", () => {
    showLive()
    const before = selectTimelineView(store(), CID)
    expect(selectTimelineView(store(), CID)).toBe(before)
    // Another conversation changing leaves this one's view alone.
    actions().setSyncState(7, "awaiting_persist")
    expect(selectTimelineView(store(), CID)).toBe(before)
  })

  it("rebuild only the turn a delta changed", () => {
    showLive()
    apply(11, { type: "turn.started", turn_id: "t121", attempt: 1 })
    apply(12, { type: "item.upsert", item: reply("a121", "t121", "") })
    const before = selectTimelineView(store(), CID)
    apply(13, {
      type: "item.append_text",
      item_id: "a121",
      channel: "text",
      from: 0,
      text: "streaming",
    })
    const after = selectTimelineView(store(), CID)
    expect(after).not.toBe(before)
    expect(after[0]).toBe(before[0])
    expect(after[1]).toBe(before[1])
    expect(after[2]).not.toBe(before[2])
    expect(after[2].items[0]).toMatchObject({ text: "streaming" })
  })

  it("keep the open requests' array through a delta", () => {
    showLive(tail({ open_requests: [approval("r1")] }))
    apply(11, { type: "item.upsert", item: reply("a121", "t120", "") })
    const before = selectOpenRequests(store(), CID)
    expect(before.map((r) => r.request_id)).toEqual(["r1"])
    apply(12, {
      type: "item.append_text",
      item_id: "a121",
      channel: "text",
      from: 0,
      text: "more",
    })
    expect(selectOpenRequests(store(), CID)).toBe(before)
    apply(13, {
      type: "request.withdrawn",
      request_id: "r1",
      cause: "other",
    })
    expect(selectOpenRequests(store(), CID)).toEqual([])
  })

  it("read the session view and find the conversation of a connection", () => {
    showLive()
    expect(selectSessionView(store(), CID)).toEqual({ title: "Fix" })
    expect(selectConversationIdByConnection(store(), CONN)).toBe(CID)
    expect(selectConversationIdByConnection(store(), "nobody")).toBeNull()
  })
})
