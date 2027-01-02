import { describe, expect, it, vi } from "vitest"

import type {
  AgentEvent,
  AgentRequest,
  EventEnvelope,
  Item,
  OlderCursor,
  SnapshotChanges,
  SnapshotSince,
  TranscriptPage,
  TranscriptSnapshot,
} from "@/lib/agent-contract"
import {
  AgentEventIntake,
  STREAM_QUEUE_CAP,
  type AgentEventIntakeDeps,
} from "@/contexts/acp/intake"
import type {
  AgentEventBatchEntry,
  ClientTranscript,
} from "@/stores/conversation-runtime-store"
import {
  applyAgentEvents,
  prependPage,
  transcriptFromSnapshot,
} from "@/stores/conversation-runtime/transcript"

const CONN = "conn-1"

function envelope(seq: number, event: AgentEvent): EventEnvelope {
  return { seq, connection_id: CONN, ...event } as EventEnvelope
}

const text = (id: string, words: string): Item => ({
  id,
  status: "in_progress",
  type: "assistant_text",
  text: words,
})
const upsert = (seq: number, item: Item) =>
  envelope(seq, { type: "item.upsert", item })
const append = (seq: number, id: string, from: number, words: string) =>
  envelope(seq, {
    type: "item.append_text",
    item_id: id,
    channel: "text",
    from,
    text: words,
  })
const output = (seq: number, id: string, words: string) =>
  envelope(seq, { type: "item.append_output", item_id: id, text: words })
const close = (seq: number, id: string) =>
  envelope(seq, { type: "item.close", item_id: id, status: "completed" })

function request(id: string): AgentRequest {
  return {
    request_id: id,
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run?",
    options: [{ option_id: "allow", label: "Allow" }],
  }
}

function snapshotAt(
  seq: number,
  items: Item[] = [],
  openRequests: AgentRequest[] = []
): TranscriptSnapshot {
  return { seq, items, open_requests: openRequests, session: {} }
}

/** A host with one conversation (7) showing the connection, a fetch the test
 *  answers by hand, and timers it fires by hand. */
function harness(conversations: number[] = [7]) {
  const transcripts = new Map<number, ClientTranscript>()
  const fetches: Array<{
    since?: SnapshotSince
    resolve: (snapshot: TranscriptSnapshot) => void
    reject: (error: unknown) => void
  }> = []
  const timers: Array<{ callback: () => void; ms: number; live: boolean }> = []
  const batches: Array<{ conversationId: number; seqs: number[] }> = []
  const onRequestOpened = vi.fn()
  const onRequestsChanged = vi.fn()
  const onProgress = vi.fn()
  const onSnapshotFailed = vi.fn()
  const shown = { conversations }
  const deps: AgentEventIntakeDeps = {
    conversationsOf: () => shown.conversations,
    fetchSnapshot: (_connectionId, since) =>
      new Promise<TranscriptSnapshot>((resolve, reject) => {
        fetches.push({ since, resolve, reject })
      }),
    setTranscript: (conversationId, transcript) => {
      transcripts.set(conversationId, transcript)
    },
    applyEvents: (conversationId, _connectionId, batch) => {
      batches.push({ conversationId, seqs: batch.map((entry) => entry.seq) })
      const current = transcripts.get(conversationId)
      if (current) {
        transcripts.set(
          conversationId,
          applyAgentEvents(current, batch as AgentEventBatchEntry[])
        )
      }
    },
    currentTranscript: (conversationId) =>
      transcripts.get(conversationId) ?? null,
    onRequestOpened,
    onRequestsChanged,
    onProgress,
    onSnapshotFailed,
    setTimer: (callback, ms) => {
      const timer = { callback, ms, live: true }
      timers.push(timer)
      return timer
    },
    clearTimer: (handle) => {
      ;(handle as { live: boolean }).live = false
    },
  }
  const intake = new AgentEventIntake(deps)
  const fireTimers = () => {
    for (const timer of timers.splice(0)) {
      if (timer.live) timer.callback()
    }
  }
  const textOf = (conversationId: number, id: string) => {
    const t = transcripts.get(conversationId)
    const pos = t?.index.get(id)
    const item = t && pos !== undefined ? t.items[pos] : undefined
    return item && "text" in item ? item.text : undefined
  }
  return {
    intake,
    transcripts,
    fetches,
    timers,
    batches,
    onRequestOpened,
    onRequestsChanged,
    onProgress,
    onSnapshotFailed,
    shown,
    fireTimers,
    textOf,
  }
}

/** Let the snapshot's `then` run. */
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

describe("AgentEventIntake: snapshot first", () => {
  it("buffers envelopes until the snapshot shows, then replays them", async () => {
    const h = harness()
    h.intake.ingest(upsert(1, text("a", "")))
    h.intake.ingest(append(2, "a", 0, "hi"))
    // The first envelope asked for the snapshot; nothing applies before it.
    expect(h.fetches).toHaveLength(1)
    expect(h.batches).toEqual([])
    expect(h.intake.isReady(CONN)).toBe(false)

    h.fetches[0].resolve(snapshotAt(0))
    await settle()
    expect(h.intake.isReady(CONN)).toBe(true)
    // The delta waits for its window; the upsert went at once.
    h.fireTimers()
    expect(h.textOf(7, "a")).toBe("hi")
  })

  it("drops what the snapshot already holds (seq at or below its seq)", async () => {
    const h = harness()
    h.intake.ingest(upsert(1, text("a", "")))
    h.intake.ingest(append(2, "a", 0, "hel"))
    h.intake.ingest(append(3, "a", 3, "lo"))
    // The snapshot was cut after seq 2.
    h.fetches[0].resolve(snapshotAt(2, [text("a", "hel")]))
    await settle()
    h.fireTimers()
    expect(h.textOf(7, "a")).toBe("hello")
    expect(h.batches.flatMap((b) => b.seqs)).toEqual([3])

    // A redelivered envelope is dropped too.
    h.intake.ingest(append(3, "a", 3, "lo"))
    h.fireTimers()
    expect(h.textOf(7, "a")).toBe("hello")
  })

  it("loads one snapshot on a gap and replays what arrived meanwhile", async () => {
    const h = harness()
    h.intake.ingest(upsert(1, text("a", "")))
    h.fetches[0].resolve(snapshotAt(0))
    await settle()
    expect(h.fetches).toHaveLength(1)

    // seq 2 and 3 went missing.
    h.intake.ingest(close(4, "a"))
    h.intake.ingest(upsert(5, text("b", "")))
    h.intake.ingest(upsert(6, text("c", "")))
    expect(h.fetches).toHaveLength(2)
    expect(h.intake.isReady(CONN)).toBe(false)

    h.fetches[1].resolve(
      snapshotAt(4, [{ ...text("a", "whole"), status: "completed" }])
    )
    await settle()
    expect(h.fetches).toHaveLength(2)
    expect(h.textOf(7, "a")).toBe("whole")
    const t = h.transcripts.get(7)!
    expect(t.items.map((item) => item.id)).toEqual(["a", "b", "c"])
    expect(t.seq).toBe(6)
  })

  it("loads exactly one more snapshot for a gap its backlog replays into", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1))
    await settle()

    // A gap (2–4 missing) loads a snapshot; meanwhile 6, 8, 9 arrive, with 7
    // missing too.
    h.intake.ingest(upsert(5, text("e", "")))
    h.intake.ingest(upsert(6, text("f", "")))
    h.intake.ingest(upsert(8, text("h", "")))
    h.intake.ingest(upsert(9, text("i", "")))
    expect(h.fetches).toHaveLength(2)

    // The snapshot is cut at 4: 5 and 6 replay, 8 finds the second gap.
    h.fetches[1].resolve(snapshotAt(4, [text("d", "")]))
    await settle()
    expect(h.fetches).toHaveLength(3)
    expect(h.intake.isReady(CONN)).toBe(false)
    expect(h.transcripts.get(7)!.items.map((item) => item.id)).toEqual([
      "d",
      "e",
      "f",
    ])

    // The follow-up snapshot is cut at 7; what was left of the backlog
    // (8 and 9) replays on it.
    h.fetches[2].resolve(snapshotAt(7, [text("d", ""), text("g", "")]))
    await settle()
    expect(h.fetches).toHaveLength(3)
    expect(h.intake.isReady(CONN)).toBe(true)
    const t = h.transcripts.get(7)!
    expect(t.items.map((item) => item.id)).toEqual(["d", "g", "h", "i"])
    expect(t.seq).toBe(9)
  })

  it("loads one more snapshot when asked again while one loads", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    void h.intake.reload(CONN)
    void h.intake.reload(CONN)
    expect(h.fetches).toHaveLength(1)
    h.fetches[0].resolve(snapshotAt(1))
    await settle()
    expect(h.fetches).toHaveLength(2)
    h.fetches[1].resolve(snapshotAt(1))
    await settle()
    expect(h.fetches).toHaveLength(2)
  })

  it("answers a reload with what became of the snapshot asked for", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    const outcome = vi.fn()
    void h.intake.reload(CONN).then(outcome)
    // From before the reload was asked for: not its answer.
    h.fetches[0].resolve(snapshotAt(1))
    await settle()
    expect(outcome).not.toHaveBeenCalled()

    const gone = new Error("gone")
    h.fetches[1].reject(gone)
    await settle()
    expect(outcome).toHaveBeenCalledExactlyOnceWith({ error: gone })

    const again = h.intake.reload(CONN)
    h.fetches[2].resolve(snapshotAt(1))
    expect(await again).toBeNull()
  })

  it("answers a reload that nothing came of as cancelled", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    // Behind the load under way, which is all there will be: the connection
    // ends before the one asked for is sent.
    const behind = h.intake.reload(CONN)
    h.intake.release(CONN)
    h.fetches[0].resolve(snapshotAt(1))
    expect(await behind).toBe("cancelled")
    expect(h.fetches).toHaveLength(1)
    expect(h.transcripts.has(7)).toBe(false)

    // Ends while the one asked for is on its way, answered or not.
    const landing = h.intake.reload(CONN)
    h.intake.release(CONN)
    h.fetches[1].resolve(snapshotAt(1))
    expect(await landing).toBe("cancelled")
    const failing = h.intake.reload(CONN)
    h.intake.release(CONN)
    h.fetches[2].reject(new Error("gone"))
    expect(await failing).toBe("cancelled")

    // Nobody shows it.
    h.shown.conversations = []
    expect(await h.intake.reload(CONN)).toBe("cancelled")
    expect(h.fetches).toHaveLength(3)
  })

  it("loads once more when the snapshot was cut before the attach", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    // The turn ended at 4 while the client was not attached yet: it is sent
    // nothing of it, and nothing follows.
    h.intake.requireSeq(CONN, 4)
    void h.intake.bind(CONN)
    expect(h.fetches).toHaveLength(1)
    h.fetches[0].resolve(snapshotAt(2, [text("a", "half")]))
    await settle()
    expect(h.fetches).toHaveLength(2)
    h.fetches[1].resolve(snapshotAt(4, [text("a", "half and the rest")]))
    await settle()
    expect(h.fetches).toHaveLength(2)
    expect(h.textOf(7, "a")).toBe("half and the rest")
  })

  it("loads once when the snapshot reaches the attach", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.intake.requireSeq(CONN, 4)
    h.fetches[0].resolve(snapshotAt(4, [text("a", "whole")]))
    await settle()
    expect(h.fetches).toHaveLength(1)
  })

  it("is current only once every conversation shows it up to the seq", async () => {
    const h = harness([7])
    expect(h.intake.isCurrent(CONN, 0)).toBe(false)
    void h.intake.bind(CONN)
    // Still loading.
    expect(h.intake.isCurrent(CONN, 0)).toBe(false)
    h.fetches[0].resolve(snapshotAt(3, [text("a", "x")]))
    await settle()
    expect(h.intake.isCurrent(CONN, 3)).toBe(true)
    expect(h.intake.isCurrent(CONN, 4)).toBe(false)
    h.intake.ingest(upsert(4, text("b", "y")))
    expect(h.intake.isCurrent(CONN, 4)).toBe(true)

    // Another conversation follows it and has nothing of it yet.
    h.shown.conversations = [7, 8]
    expect(h.intake.isCurrent(CONN, 4)).toBe(false)
    // One that nobody shows has nothing to keep.
    h.shown.conversations = []
    expect(h.intake.isCurrent(CONN, 4)).toBe(false)
  })

  it("reloads on a rewind to an item before the loaded window", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve({
      ...snapshotAt(3, [text("a", "x"), text("b", "y")]),
      older: { before: 5, prefix_hash: "h5" },
    })
    await settle()

    // An item it holds: the cut is applied here, nothing reloads.
    h.intake.ingest(envelope(4, { type: "thread.truncate", item_id: "b" }))
    expect(h.fetches).toHaveLength(1)
    expect(h.transcripts.get(7)!.items.map((item) => item.id)).toEqual(["a"])

    // One in the turns before the window: the snapshot says what is left.
    h.intake.ingest(envelope(5, { type: "thread.truncate", item_id: "old" }))
    expect(h.fetches).toHaveLength(2)
    h.fetches[1].resolve(snapshotAt(5, [text("z", "")]))
    await settle()
    expect(h.transcripts.get(7)!.items.map((item) => item.id)).toEqual(["z"])
  })

  it("does not reload on a rewind to an unknown item of a whole transcript", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(3, [text("a", "x")]))
    await settle()
    h.intake.ingest(envelope(4, { type: "thread.truncate", item_id: "old" }))
    expect(h.fetches).toHaveLength(1)
  })

  it("keeps envelopes for a connection nobody shows until a view binds it", async () => {
    const h = harness([])
    h.intake.ingest(upsert(1, text("a", "x")))
    expect(h.fetches).toHaveLength(0)

    h.shown.conversations = [7]
    void h.intake.bind(CONN)
    expect(h.fetches).toHaveLength(1)
    h.fetches[0].resolve(snapshotAt(0))
    await settle()
    expect(h.textOf(7, "a")).toBe("x")
  })

  it("tries the snapshot again after a failed load", async () => {
    const h = harness()
    h.intake.ingest(upsert(1, text("a", "x")))
    h.fetches[0].reject(new Error("offline"))
    await settle()
    expect(h.intake.isReady(CONN)).toBe(false)

    h.intake.ingest(upsert(2, text("b", "y")))
    expect(h.fetches).toHaveLength(2)
    h.fetches[1].resolve(snapshotAt(0))
    await settle()
    expect(h.transcripts.get(7)!.items.map((item) => item.id)).toEqual([
      "a",
      "b",
    ])
  })

  it("tells every conversation it shows in that its snapshot failed", async () => {
    const h = harness([7, 8])
    const error = new Error("no such command")
    void h.intake.bind(CONN)
    h.fetches[0].reject(error)
    await settle()
    expect(h.onSnapshotFailed.mock.calls).toEqual([
      [7, error],
      [8, error],
    ])

    // Not of a connection that is gone by then.
    void h.intake.bind(CONN)
    h.intake.release(CONN)
    h.fetches[1].reject(error)
    await settle()
    expect(h.onSnapshotFailed).toHaveBeenCalledTimes(2)
  })

  it("shows the transcript in every conversation following the connection", async () => {
    const h = harness([7, 8])
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(3, [text("a", "x")]))
    await settle()
    expect(h.textOf(7, "a")).toBe("x")
    expect(h.textOf(8, "a")).toBe("x")
    h.intake.ingest(upsert(4, text("b", "y")))
    expect(h.textOf(7, "b")).toBe("y")
    expect(h.textOf(8, "b")).toBe("y")
  })
})

describe("AgentEventIntake: what changed since", () => {
  const OLDER: OlderCursor = { before: 5, prefix_hash: "h5" }
  const changed = (
    seq: number,
    items: Item[],
    changes: SnapshotChanges,
    older: OlderCursor = OLDER
  ): TranscriptSnapshot => ({ ...snapshotAt(seq, items), older, changes })
  const idsOf = (h: ReturnType<typeof harness>) =>
    h.transcripts.get(7)!.items.map((item) => item.id)

  /** Shown up to 4: `a` said, `b` half said. */
  async function shown(conversations?: number[]) {
    const h = harness(conversations)
    void h.intake.bind(CONN)
    h.fetches[0].resolve({
      ...snapshotAt(3, [text("a", "x"), text("b", "")]),
      older: OLDER,
    })
    await settle()
    h.intake.ingest(append(4, "b", 0, "hel"))
    return h
  }

  it("asks from where it is, and puts the answer into what it shows", async () => {
    const h = await shown()
    expect(h.fetches[0].since).toBeUndefined()
    const before = h.transcripts.get(7)!

    // The link was down; what came of it since is on the server only.
    void h.intake.bind(CONN)
    expect(h.fetches[1].since).toEqual({ seq: 4, older: OLDER })
    // Said while the answer is on its way: on top of it.
    h.intake.ingest(append(8, "b", 5, "!"))
    h.fetches[1].resolve(
      changed(7, [text("b", "hello"), text("c", "new")], {
        at: [1, 2],
        items: 3,
        turns: 0,
      })
    )
    await settle()
    h.fireTimers()
    expect(h.fetches).toHaveLength(2)
    expect(idsOf(h)).toEqual(["a", "b", "c"])
    expect(h.textOf(7, "b")).toBe("hello!")
    const t = h.transcripts.get(7)!
    expect(t.items[0]).toBe(before.items[0])
    // The turns above the window are the ones it was loaded with.
    expect(t.loaded).toBe(before.loaded)

    // And from there the next time, for a gap as well.
    h.intake.ingest(upsert(12, text("e", "")))
    expect(h.fetches[2].since).toEqual({ seq: 8, older: OLDER })
  })

  it("takes the whole window from a server that sends it", async () => {
    const h = await shown()
    void h.intake.bind(CONN)
    h.fetches[1].resolve(snapshotAt(9, [text("z", "")]))
    await settle()
    expect(h.fetches).toHaveLength(2)
    expect(idsOf(h)).toEqual(["z"])
  })

  it("loads the whole window once when the answer doesn't fit", async () => {
    const h = await shown()
    void h.intake.bind(CONN)
    h.fetches[1].resolve(
      changed(7, [text("c", "")], { at: [2], items: 9, turns: 0 })
    )
    await settle()
    // What is shown stays until then, and nothing lands on it.
    expect(idsOf(h)).toEqual(["a", "b"])
    h.intake.ingest(upsert(8, text("d", "")))
    expect(idsOf(h)).toEqual(["a", "b"])
    expect(h.fetches).toHaveLength(3)
    expect(h.fetches[2].since).toBeUndefined()
    h.fetches[2].resolve(snapshotAt(7, [text("z", "")]))
    await settle()
    expect(h.fetches).toHaveLength(3)
    expect(idsOf(h)).toEqual(["z", "d"])
  })

  it("loads the whole window when it is asked to, also after a failure", async () => {
    const h = await shown()
    void h.intake.reload(CONN)
    expect(h.fetches[1].since).toBeUndefined()
    h.fetches[1].reject(new Error("offline"))
    await settle()
    h.intake.ingest(upsert(5, text("c", "")))
    expect(h.fetches[2].since).toBeUndefined()
    h.fetches[2].resolve(snapshotAt(4, [text("a", "x")]))
    await settle()

    // Behind one that asks for the changes: that one's answer isn't it.
    void h.intake.bind(CONN)
    expect(h.fetches[3].since).toEqual({ seq: 5, older: null })
    void h.intake.reload(CONN)
    h.fetches[3].resolve(snapshotAt(5, [text("a", "x")]))
    await settle()
    expect(h.fetches).toHaveLength(5)
    expect(h.fetches[4].since).toBeUndefined()
  })

  it("asks again for the changes after a failure to get them", async () => {
    const h = await shown()
    void h.intake.bind(CONN)
    h.fetches[1].reject(new Error("offline"))
    await settle()
    h.intake.ingest(upsert(5, text("c", "")))
    expect(h.fetches[2].since).toEqual({ seq: 4, older: OLDER })
  })

  it("loads the whole window while several conversations show it", async () => {
    const h = await shown([7, 8])
    void h.intake.bind(CONN)
    expect(h.fetches[1].since).toBeUndefined()

    // Another one joins: it has nothing of it yet.
    const one = await shown()
    one.shown.conversations = [7, 8]
    void one.intake.bind(CONN)
    expect(one.fetches[1].since).toBeUndefined()
  })

  it("loads the whole window for one that missed something it took", async () => {
    const h = await shown()
    // Said while the conversation showed something else.
    h.shown.conversations = []
    h.intake.ingest(upsert(5, text("c", "")))
    h.shown.conversations = [7]
    h.intake.ingest(upsert(6, text("d", "")))
    void h.intake.bind(CONN)
    expect(h.fetches[1].since).toBeUndefined()
  })

  it("loads the whole window of another connection", async () => {
    const h = await shown()
    // The conversation goes on at another agent's connection.
    void h.intake.bind("conn-2")
    expect(h.fetches[1].since).toBeUndefined()
    h.fetches[1].resolve(snapshotAt(2, [text("n", "")]))
    await settle()
    // Which has a count of its own.
    void h.intake.bind("conn-2")
    expect(h.fetches[2].since).toEqual({ seq: 2, older: null })

    // Back at the first one, whose transcript is no longer what is shown.
    void h.intake.bind(CONN)
    expect(h.fetches[3].since).toBeUndefined()
  })

  it("loads the whole window while an item is out of step", async () => {
    const h = await shown()
    h.intake.ingest(append(5, "b", 40, "?"))
    void h.intake.bind(CONN)
    expect(h.fetches[1].since).toBeUndefined()
  })

  it("keeps the pages above the window, and asks for them too", async () => {
    const h = await shown()
    const first: OlderCursor = { before: 1, prefix_hash: "h1" }
    const page = { seq: 4, items: [text("p", "")], older: first }
    h.transcripts.set(7, prependPage(h.transcripts.get(7)!, page))
    void h.intake.bind(CONN)
    // From before the page came: it isn't cut where the window is.
    expect(h.fetches[1].since).toEqual({ seq: 3, older: first })
    h.fetches[1].resolve(
      changed(6, [text("c", "")], { at: [3], items: 4, turns: 0 }, first)
    )
    await settle()
    expect(idsOf(h)).toEqual(["p", "a", "b", "c"])
  })

  it("puts the answer into what it was asked for when a page comes first", async () => {
    const h = await shown()
    void h.intake.bind(CONN)
    // Read later than the answer or not, nobody knows: it is loaded again.
    const page = { seq: 9, items: [text("p", "")] }
    h.transcripts.set(7, prependPage(h.transcripts.get(7)!, page))
    h.fetches[1].resolve(
      changed(6, [text("c", "")], { at: [2], items: 3, turns: 0 })
    )
    await settle()
    expect(h.fetches).toHaveLength(2)
    expect(idsOf(h)).toEqual(["a", "b", "c"])
    expect(h.transcripts.get(7)!.older).toEqual(OLDER)
  })
})

describe("AgentEventIntake: what changed, beside the whole window", () => {
  type Said = (seq: number) => EventEnvelope
  /** The window starts at the second turn. */
  const WINDOW: OlderCursor = { before: 1, prefix_hash: "h1" }

  /** A server that took every event: it knows which of two items is newer,
   *  and what has to be told after any `seq`. */
  function server(...events: Said[]) {
    const states = [transcriptFromSnapshot(snapshotAt(0), CONN)]
    const say = (said: Said): EventEnvelope => {
      const event = said(states.length)
      const batch = [{ seq: event.seq, event }]
      states.push(applyAgentEvents(states[states.length - 1], batch))
      return event
    }
    /** The turns from `older` on and their items, now or as of `seq`. */
    const cut = (older: OlderCursor | null, seq = states.length - 1) => {
      const { turns, items, membership } = states[seq]
      const first = older?.before ?? 0
      const above = new Set(turns.slice(0, first).map((turn) => turn.turn_id))
      return {
        turns: turns.slice(first),
        items: items.filter(
          (item) => !above.has(membership.get(item.id) ?? "")
        ),
      }
    }
    const whole = (older: OlderCursor | null): TranscriptSnapshot => ({
      ...snapshotAt(states.length - 1),
      ...cut(older),
      ...(older ? { older } : {}),
    })
    const changesSince = (since: SnapshotSince): TranscriptSnapshot => {
      const older = since.older ?? null
      const had = cut(older, since.seq)
      const now = cut(older)
      const items = now.items.filter((item) => !had.items.includes(item))
      const ids = now.items.map((item) => item.id)
      const known = states
        .slice(since.seq)
        .flatMap((state) => state.items.map((item) => item.id))
      return {
        ...whole(older),
        turns: now.turns.filter((turn) => !had.turns.includes(turn)),
        items,
        changes: {
          at: items.map((item) => now.items.indexOf(item)),
          items: now.items.length,
          turns: now.turns.length,
          removed: known.filter((id) => !ids.includes(id)),
        },
      }
    }
    /** The page before the window. */
    const page = (): TranscriptPage => {
      const all = cut(null)
      const window = cut(WINDOW)
      return {
        seq: states.length - 1,
        turns: all.turns.filter((turn) => !window.turns.includes(turn)),
        items: all.items.filter((item) => !window.items.includes(item)),
      }
    }
    events.forEach(say)
    return { say, cut, whole, changesSince, page }
  }

  async function follow(
    s: ReturnType<typeof server>,
    older: OlderCursor | null
  ) {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(s.whole(older))
    await settle()
    return h
  }

  /** Every text, status, id and place is the server's. */
  function expectWhole(
    h: ReturnType<typeof harness>,
    s: ReturnType<typeof server>
  ) {
    const { turns, items, older } = h.transcripts.get(7)!
    expect({ turns, items }).toEqual(s.cut(older))
  }

  /** The link was down: what changed comes, in one load. Where it asked
   *  from. */
  async function reconnect(
    h: ReturnType<typeof harness>,
    s: ReturnType<typeof server>
  ): Promise<SnapshotSince> {
    const loads = h.fetches.length
    void h.intake.bind(CONN)
    const since = h.fetches[loads].since!
    expect(since).toBeDefined()
    h.fetches[loads].resolve(s.changesSince(since))
    await settle()
    expect(h.fetches).toHaveLength(loads + 1)
    expectWhole(h, s)
    return since
  }

  const said =
    (item: Item): Said =>
    (seq) =>
      upsert(seq, item)
  const rebound: Said = (seq) =>
    envelope(seq, { type: "item.rebind", from: "p", to: "d" })
  const stale = { ...text("d", "stale"), status: "completed" } as Item

  it("asks for the outcome of a rebind of two items it was loaded with", async () => {
    const s = server(said(text("p", "")), said(stale), (seq) =>
      append(seq, "p", 0, "fresh")
    )
    const h = await follow(s, null)

    // Nothing changed by the time of the answer; the rebind overtakes it.
    void h.intake.bind(CONN)
    const nothing = s.changesSince(h.fetches[1].since!)
    expect(nothing.items).toEqual([])
    h.intake.ingest(s.say(rebound))
    h.fetches[1].resolve(nothing)
    await settle()
    expect(h.fetches).toHaveLength(3)
    expect(h.fetches[2].since).toEqual({ seq: 3, older: null })

    // What follows the rebind waits with it.
    const merged = s.changesSince(h.fetches[2].since!)
    h.intake.ingest(s.say((seq) => append(seq, "d", 5, "!")))
    h.fetches[2].resolve(merged)
    await settle()
    h.fireTimers()
    expect(h.fetches).toHaveLength(3)
    expect(h.textOf(7, "d")).toBe("fresh!")
    expectWhole(h, s)

    s.say((seq) => close(seq, "d"))
    await reconnect(h, s)
    await reconnect(h, s)
  })

  it("asks for it as well when the rebind comes on its own", async () => {
    const s = server(said(stale), said(text("p", "fresh")))
    const h = await follow(s, null)
    h.intake.ingest(s.say(rebound))
    expect(h.fetches).toHaveLength(2)
    h.fetches[1].resolve(s.changesSince(h.fetches[1].since!))
    await settle()
    expect(h.textOf(7, "d")).toBe("fresh")
    expectWhole(h, s)
    await reconnect(h, s)
    await reconnect(h, s)
  })

  it("merges the two itself where it saw which is newer", async () => {
    const s = server(said(text("p", "")), said(stale))
    const h = await follow(s, null)
    h.intake.ingest(s.say((seq) => append(seq, "p", 0, "fresh")))
    h.fireTimers()
    h.intake.ingest(s.say(rebound))
    expect(h.fetches).toHaveLength(1)
    expect(h.textOf(7, "d")).toBe("fresh")
    expectWhole(h, s)
    await reconnect(h, s)
    await reconnect(h, s)
  })

  const started =
    (id: string): Said =>
    (seq) =>
      envelope(seq, { type: "turn.started", turn_id: id, attempt: 1 })
  const ended =
    (id: string): Said =>
    (seq) =>
      envelope(seq, {
        type: "turn.completed",
        turn_id: id,
        attempt: 1,
        stop_reason: "end_turn",
      })
  /** A turn that left `item`, and the one after it, which the window has. */
  const twoTurns = (item: object) =>
    server(
      started("t1"),
      said({ ...item, turn_id: "t1" } as Item),
      ended("t1"),
      started("t2"),
      said({ ...text("a", "hi"), turn_id: "t2" })
    )

  it("hears of work that ended before its page was in", async () => {
    const s = twoTurns({
      id: "x",
      status: "in_progress",
      type: "background_task",
      task_id: "x",
      kind: "other",
      name: "build",
    })
    const h = await follow(s, WINDOW)
    const page = s.page()
    h.intake.ingest(s.say((seq) => close(seq, "x")))
    h.intake.ingest(s.say(said({ ...text("b", "new"), turn_id: "t2" })))
    h.transcripts.set(7, prependPage(h.transcripts.get(7)!, page))

    // From the page on, though it has all that came after that.
    expect(await reconnect(h, s)).toEqual({ seq: 5, older: null })
    expect(h.transcripts.get(7)!.items[0].status).toBe("completed")
    expect(await reconnect(h, s)).toEqual({ seq: 7, older: null })
  })

  it("doesn't keep twice what a page had before it came as an event", async () => {
    const s = twoTurns({
      id: "c",
      status: "completed",
      type: "tool_call",
      name: "Bash",
      canonical: "shell",
      output: "one",
    })
    const h = await follow(s, WINDOW)
    const late = s.say((seq) => output(seq, "c", " two"))
    h.transcripts.set(7, prependPage(h.transcripts.get(7)!, s.page()))
    h.intake.ingest(late)
    h.fireTimers()

    expect(await reconnect(h, s)).toEqual({ seq: 5, older: null })
    expect(h.transcripts.get(7)!.items[0]).toMatchObject({ output: "one two" })
    expect(await reconnect(h, s)).toEqual({ seq: 6, older: null })
  })
})

describe("AgentEventIntake: delta coalescing", () => {
  async function ready() {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1, [text("a", "")]))
    await settle()
    return h
  }

  it("coalesces text and output deltas into one batch per window", async () => {
    const h = await ready()
    h.intake.ingest(append(2, "a", 0, "one "))
    h.intake.ingest(append(3, "a", 4, "two "))
    h.intake.ingest(output(4, "a", "ignored"))
    h.intake.ingest(append(5, "a", 8, "three"))
    expect(h.batches).toEqual([])
    // One window armed for the run.
    expect(h.timers.filter((timer) => timer.live)).toHaveLength(1)

    h.fireTimers()
    expect(h.batches).toEqual([{ conversationId: 7, seqs: [2, 3, 4, 5] }])
    expect(h.textOf(7, "a")).toBe("one two three")
  })

  it("lands the pending deltas before a non-delta, in the same batch", async () => {
    const h = await ready()
    h.intake.ingest(append(2, "a", 0, "done"))
    h.intake.ingest(close(3, "a"))
    expect(h.batches).toEqual([{ conversationId: 7, seqs: [2, 3] }])
    // The window was disarmed with the batch.
    expect(h.timers.every((timer) => !timer.live)).toBe(true)
    const t = h.transcripts.get(7)!
    expect(t.items[0]).toMatchObject({ text: "done", status: "completed" })
  })

  it("flushes on demand", async () => {
    const h = await ready()
    h.intake.ingest(append(2, "a", 0, "now"))
    h.intake.flush(CONN)
    expect(h.batches).toEqual([{ conversationId: 7, seqs: [2] }])
  })

  it("flushes at the queue cap without waiting for the window", async () => {
    const h = await ready()
    let from = 0
    for (let i = 0; i < STREAM_QUEUE_CAP; i++) {
      h.intake.ingest(append(2 + i, "a", from, "x"))
      from += 1
    }
    expect(h.batches).toHaveLength(1)
    expect(h.batches[0].seqs).toHaveLength(STREAM_QUEUE_CAP)
  })

  it("sizes the window by the text the batch grows", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1, [text("a", "x".repeat(40_000))]))
    await settle()
    h.intake.ingest(append(2, "a", 40_000, "y"))
    const long = h.timers[h.timers.length - 1].ms

    const short = harness()
    void short.intake.bind(CONN)
    short.fetches[0].resolve(snapshotAt(1, [text("a", "")]))
    await settle()
    short.intake.ingest(append(2, "a", 0, "y"))
    expect(long).toBeGreaterThan(short.timers[short.timers.length - 1].ms)
  })

  it("drops a released connection's armed window", async () => {
    const h = await ready()
    h.intake.ingest(append(2, "a", 0, "late"))
    h.intake.release(CONN)
    h.fireTimers()
    expect(h.batches).toEqual([])
  })

  it("drops every armed window on dispose, and takes envelopes afresh", async () => {
    const h = await ready()
    h.intake.ingest(append(2, "a", 0, "late"))
    h.intake.dispose()
    h.fireTimers()
    expect(h.batches).toEqual([])
    // A remount keeps using it: the next envelope loads a snapshot again.
    h.intake.ingest(upsert(3, text("b", "")))
    expect(h.fetches).toHaveLength(2)
  })
})

describe("AgentEventIntake: requests", () => {
  it("announces each request it had not seen, once", async () => {
    const h = harness([7, 8])
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1))
    await settle()

    const opened = envelope(2, { type: "request.open", request: request("r1") })
    h.intake.ingest(opened)
    // Opened again (reworded): not news.
    h.intake.ingest(
      envelope(3, { type: "request.open", request: request("r1") })
    )
    expect(h.onRequestOpened).toHaveBeenCalledTimes(1)
    expect(h.onRequestOpened).toHaveBeenCalledWith(CONN, request("r1"), 7)

    // Settled and opened anew under the same id: news again.
    h.intake.ingest(
      envelope(4, {
        type: "request.withdrawn",
        request_id: "r1",
        cause: "other",
      })
    )
    h.intake.ingest(
      envelope(5, { type: "request.open", request: request("r1") })
    )
    expect(h.onRequestOpened).toHaveBeenCalledTimes(2)
  })

  it("announces a question the backend keeps once, though it opens again", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1))
    await settle()
    const opens = (seq: number) =>
      h.intake.ingest(
        envelope(seq, { type: "request.open", request: request("cq-1") })
      )
    opens(2)
    h.intake.ingest(
      envelope(3, {
        type: "request.withdrawn",
        request_id: "cq-1",
        cause: "session_ended",
      })
    )
    opens(4)
    expect(h.onRequestOpened).toHaveBeenCalledTimes(1)
    expect(h.intake.openRequestsOf(CONN)).toHaveLength(1)
  })

  it("takes the first snapshot's requests as seen, a later one's as news", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1, [], [request("old")]))
    await settle()
    expect(h.onRequestOpened).not.toHaveBeenCalled()

    // A gap; the snapshot that closes it brings a request opened meanwhile.
    h.intake.ingest(upsert(5, text("a", "")))
    h.fetches[1].resolve(snapshotAt(5, [], [request("old"), request("new")]))
    await settle()
    expect(h.onRequestOpened).toHaveBeenCalledTimes(1)
    expect(h.onRequestOpened).toHaveBeenCalledWith(CONN, request("new"), 7)
  })

  it("does not announce again a request that opened and settled while a snapshot loaded", async () => {
    const h = harness()
    void h.intake.bind(CONN)
    h.fetches[0].resolve(snapshotAt(1))
    await settle()

    // A gap loads a snapshot; the request opens (announced) and is answered
    // while it loads, and the snapshot is cut between the two.
    h.intake.ingest(upsert(3, text("a", "")))
    h.intake.ingest(
      envelope(4, { type: "request.open", request: request("r1") })
    )
    expect(h.onRequestOpened).toHaveBeenCalledTimes(1)
    h.intake.ingest(
      envelope(5, {
        type: "request.resolved",
        request_id: "r1",
        answer: { type: "option", option_id: "allow" },
      })
    )
    h.fetches[1].resolve(snapshotAt(4, [text("a", "")], [request("r1")]))
    await settle()
    expect(h.onRequestOpened).toHaveBeenCalledTimes(1)
    expect(h.intake.openRequestsOf(CONN)).toEqual([])
    expect(h.transcripts.get(7)!.openRequests).toEqual([])
  })
})

describe("AgentEventIntake: open requests of every connection", () => {
  const openIds = (h: ReturnType<typeof harness>) =>
    h.intake.openRequestsOf(CONN).map((r) => r.request_id)
  const open = (seq: number, id: string) =>
    envelope(seq, { type: "request.open", request: request(id) })
  const resolved = (seq: number, id: string) =>
    envelope(seq, {
      type: "request.resolved",
      request_id: id,
      answer: { type: "option", option_id: "allow" },
    })

  it("keeps a connection's requests though no conversation shows it", () => {
    const h = harness([])
    h.intake.ingest(open(1, "r1"))
    h.intake.ingest(open(2, "r2"))
    expect(openIds(h)).toEqual(["r1", "r2"])
    // Announced once each, with no conversation to name.
    expect(h.onRequestOpened).toHaveBeenCalledTimes(2)
    expect(h.onRequestOpened).toHaveBeenCalledWith(CONN, request("r1"), null)
    expect(h.onRequestsChanged).toHaveBeenCalledWith(CONN)

    h.intake.ingest(resolved(3, "r1"))
    expect(openIds(h)).toEqual(["r2"])
    // A redelivered open is not taken twice.
    h.intake.ingest(open(2, "r2"))
    expect(h.onRequestOpened).toHaveBeenCalledTimes(2)
  })

  it("has a snapshot replace them, keeping what arrived after it", async () => {
    const h = harness()
    h.intake.ingest(open(1, "stale"))
    // Arrives while the snapshot loads, after the point it is cut at.
    h.intake.ingest(open(4, "late"))
    h.fetches[0].resolve(snapshotAt(3, [], [request("current")]))
    await settle()
    expect(openIds(h)).toEqual(["current", "late"])
  })

  it("clears them when the session ends, and when the connection goes", () => {
    const h = harness([])
    h.intake.ingest(open(1, "r1"))
    h.onRequestsChanged.mockClear()
    h.intake.clearRequests(CONN)
    expect(openIds(h)).toEqual([])
    expect(h.onRequestsChanged).toHaveBeenCalledTimes(1)

    h.intake.ingest(open(2, "r2"))
    h.onRequestsChanged.mockClear()
    h.intake.release(CONN)
    expect(openIds(h)).toEqual([])
    expect(h.onRequestsChanged).toHaveBeenCalledTimes(1)
  })
})

describe("AgentEventIntake: progress", () => {
  const call = (id: string): Item =>
    ({
      id,
      status: "in_progress",
      type: "tool_call",
      name: "Bash",
      canonical: "shell",
    }) as Item

  it("tells what the model says or calls from a call going on", async () => {
    const h = harness()
    h.intake.ingest(upsert(1, text("old", "")))
    h.fetches[0].resolve(snapshotAt(1, [text("old", "said")]))
    await settle()
    // What the snapshot holds is not news.
    expect(h.onProgress).not.toHaveBeenCalled()

    const told = (event: EventEnvelope) => {
      h.onProgress.mockClear()
      h.intake.ingest(event)
      return h.onProgress.mock.calls.map(([, callOnly]) => callOnly)
    }
    expect(told(append(2, "old", 4, "!"))).toEqual([false])
    expect(told(upsert(3, text("old", "said!")))).toEqual([])
    expect(told(upsert(4, call("c1")))).toEqual([false])
    expect(told(output(5, "c1", "ok"))).toEqual([true])
    expect(told(upsert(6, call("c1")))).toEqual([true])
    expect(told(upsert(7, text("new", "")))).toEqual([false])
    expect(told(close(8, "c1"))).toEqual([])
  })
})
