import { afterEach, describe, expect, it } from "vitest"
import {
  computeTurnMetadataPatches,
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import type { DbConversationDetail, MessageTurn, TurnUsage } from "@/lib/types"

// The post-turn reparse (`syncTurnMetadata`) backfills usage/duration/model
// onto this session's completed local turns by aligning them to a fresh parse.
// The parse contains persisted history + this session's turns; only the tail
// past `persistedAssistantCount` may align to `localTurns`. These tests pin the
// history anchor — without it, resuming a conversation folded every prior
// turn's stats into the first new reply (first reply after resume showed the
// SUM of all durations; second reply onward was correct; a full reload fixed
// every reply because it renders parsed turns directly) — and the per-round
// alignment: both sides split one reply into several sub-turns, by different
// rules, so only the user turns between replies can say which parsed sub-turns
// belong to which local reply.

function usage(input: number, output = 0): TurnUsage {
  return {
    input_tokens: input,
    output_tokens: output,
    cache_creation_input_tokens: 0,
    cache_read_input_tokens: 0,
  }
}

function asst(over: Partial<MessageTurn>): MessageTurn {
  return {
    id: "a",
    role: "assistant",
    blocks: [],
    timestamp: "2026-01-01T00:00:00Z",
    ...over,
  }
}

/** A prompt whose text is its id: the tab's copy and the parse's pair by it. */
function user(id: string): MessageTurn {
  return {
    id,
    role: "user",
    blocks: [{ type: "text", text: id }],
    timestamp: "2026-01-01T00:00:00Z",
  }
}

function system(id: string): MessageTurn {
  return {
    id,
    role: "system",
    blocks: [{ type: "turn_error", message: "boom" }],
    timestamp: "2026-01-01T00:00:00Z",
  }
}

/** A local (live-stream) assistant turn: it carries no stats of its own. */
function live(id: string): MessageTurn {
  return asst({ id })
}

/** Three settled rounds of history, one assistant turn each. */
const HISTORY: MessageTurn[] = [
  user("u0"),
  asst({ id: "h0", duration_ms: 5000, usage: usage(100) }),
  user("u1"),
  asst({ id: "h1", duration_ms: 7000, usage: usage(200) }),
  user("u2"),
  asst({ id: "h2", duration_ms: 9000, usage: usage(300) }),
]

function durations(patches: { index: number; duration_ms?: number | null }[]) {
  return Object.fromEntries(patches.map((p) => [p.index, p.duration_ms]))
}

describe("computeTurnMetadataPatches", () => {
  it("does not fold historical turns' stats into the first reply after resume", () => {
    // Resume a conversation with 3 historical assistant turns (in `detail`),
    // then send one prompt. localTurns = [user, assistant] → assistant at 1.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("live")],
      parsedTurns: [
        ...HISTORY,
        user("p"),
        asst({ id: "new", duration_ms: 1234, usage: usage(50) }),
      ],
      persistedAssistantCount: 3,
      parseOpensAtBatch: false,
    })

    // The new reply gets ITS OWN duration/usage — not 1234 + 5000+7000+9000.
    // It is the thread's tail, which forks at the right place unnamed; the
    // next round's sync names it.
    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: 1234,
        usage: usage(50),
        model: undefined,
        completed_at: undefined,
        source_turn_id: undefined,
      },
    ])
  })

  it("folds extra parser sub-turns into the reply's first local turn", () => {
    // Fresh conversation: the parser split one live reply into 3 sub-turns,
    // but the live stream produced a single assistant turn (index 1). Their
    // stats must sum so the post-stream total matches a fresh reload.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("live")],
      parsedTurns: [
        user("p"),
        asst({ id: "s0", duration_ms: 1000, usage: usage(10, 1) }),
        asst({ id: "s1", duration_ms: 2000, usage: usage(20, 2) }),
        asst({
          id: "s2",
          duration_ms: 3000,
          usage: usage(30, 3),
          model: "gpt-x",
          completed_at: "2026-01-01T00:05:00Z",
        }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: 6000,
        usage: usage(60, 6),
        model: "gpt-x",
        // Completion time is the matched (last) sub-turn's, not aggregated.
        completed_at: "2026-01-01T00:05:00Z",
        // No fork anchor yet: the reply is the thread's tail, and nothing
        // after it proves the parse holds all of it.
        source_turn_id: undefined,
      },
    ])
  })

  it("folds only this session's sub-turns after resume, never history", () => {
    // Resume (3 historical), then a reply the parser split into 2 sub-turns
    // while the live stream produced a single assistant turn (index 1).
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("live")],
      parsedTurns: [
        ...HISTORY,
        user("p"),
        asst({ id: "n0", duration_ms: 400, usage: usage(4) }),
        asst({ id: "n1", duration_ms: 600, usage: usage(6), model: "m" }),
      ],
      persistedAssistantCount: 3,
      parseOpensAtBatch: false,
    })

    // 400 + 600 = 1000 (only n0 + n1), usage 4 + 6 = 10 — history excluded.
    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: 1000,
        usage: usage(10),
        model: "m",
        completed_at: undefined,
        source_turn_id: undefined,
      },
    ])
  })

  it("gives every reply of a tab left open its own sub-turns, not just the first", () => {
    // The reported bug: a tab keeps its `localTurns` across every prompt sent
    // in it, and each reply is several sub-turns on BOTH sides, split by
    // different rules — here the live stream split each reply in two while
    // the parser split them in four and five. Aligned as one flat list, the
    // whole surplus rolled into the session's first reply and the second got
    // only its last two parsed sub-turns: 30 seconds of a reply that ran for
    // 14.5 minutes.
    const min = 60_000
    const patches = computeTurnMetadataPatches({
      localTurns: [
        user("p1"),
        live("r1-a"),
        live("r1-b"),
        user("p2"),
        live("r2-a"),
        live("r2-b"),
      ],
      parsedTurns: [
        user("p1"),
        asst({ id: "a1", duration_ms: 1 * min, usage: usage(1) }),
        asst({ id: "a2", duration_ms: 2 * min, usage: usage(2) }),
        asst({ id: "a3", duration_ms: 3 * min, usage: usage(3) }),
        asst({ id: "a4", duration_ms: 4 * min, usage: usage(4) }),
        user("p2"),
        asst({ id: "b1", duration_ms: 5 * min, usage: usage(10) }),
        asst({ id: "b2", duration_ms: 4 * min, usage: usage(20) }),
        asst({ id: "b3", duration_ms: 5 * min, usage: usage(30) }),
        asst({ id: "b4", duration_ms: 20_000, usage: usage(40) }),
        asst({ id: "b5", duration_ms: 10_000, usage: usage(50) }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({
      1: 1 * min + 2 * min + 3 * min,
      2: 4 * min,
      4: 5 * min + 4 * min + 5 * min + 20_000,
      5: 10_000,
    })
    // Tokens ride the same alignment: the second reply's two local turns add
    // up to all five of its parsed sub-turns, and nothing of the first.
    expect(patches[2].usage).toEqual(usage(10 + 20 + 30 + 40))
    expect(patches[3].usage).toEqual(usage(50))
  })

  it("pairs replies across a steer and a failed round's closing line", () => {
    // A message sent mid-reply is a user turn on both sides — the live
    // stream's steering group and the parser's folded `queued_command` — so it
    // splits that reply into two rounds. A failed round's `system` line opens
    // none: the next prompt does.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        user("p1"),
        live("r1"),
        user("steer"),
        live("r1-after"),
        system("err"),
        user("p2"),
        live("r2"),
      ],
      parsedTurns: [
        user("p1"),
        asst({ id: "a1", duration_ms: 100 }),
        asst({ id: "a2", duration_ms: 200 }),
        user("steer"),
        asst({ id: "b1", duration_ms: 300 }),
        system("err"),
        user("p2"),
        asst({ id: "c1", duration_ms: 400 }),
        asst({ id: "c2", duration_ms: 500 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({ 1: 300, 3: 300, 6: 900 })
  })

  it("leaves the newest reply unpatched while the parse lags a whole round", () => {
    // Two prompts in the tab, but the transcript has not reached the second
    // one yet. Its round must not borrow the first reply's sub-turns — first-
    // write-wins would lock them in — so it stays unpatched for the retry.
    const localTurns = [user("p1"), live("r1"), user("p2"), live("r2")]
    const firstRound = [
      user("p1"),
      asst({ id: "a1", duration_ms: 100, usage: usage(1) }),
      asst({ id: "a2", duration_ms: 200, usage: usage(2) }),
    ]
    for (const parsedTurns of [firstRound, [...firstRound, user("p2")]]) {
      for (const parseOpensAtBatch of [true, false]) {
        const patches = computeTurnMetadataPatches({
          localTurns,
          parsedTurns,
          persistedAssistantCount: 0,
          parseOpensAtBatch,
        })
        expect(durations(patches)).toEqual({ 1: 300 })
      }
    }
  })

  it("pairs a parse cut at a deduped viewer prompt from its start, even a round behind", () => {
    // A viewer batch whose first prompt deduped against `detail` opens on the
    // reply, and the parse is cut right after that prompt. With the second
    // prompt not on disk yet, the parse holds ONE round to the tab's two:
    // the first reply's 10 minutes belong to the first reply, and the newest
    // stays unpatched — never the other way round, which first-write-wins
    // would lock in.
    const patches = computeTurnMetadataPatches({
      localTurns: [live("l1"), user("p2"), live("l2")],
      parsedTurns: [asst({ id: "a1", duration_ms: 600_000, usage: usage(10) })],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({ 0: 600_000 })
  })

  it("ignores rounds the parse holds beyond the tab's", () => {
    // Another client's prompt (and the start of its reply) can reach the
    // transcript before this tab takes it in. Paired from the end, every
    // reply would have shifted one round on; paired from the batch's start,
    // the extra round is simply not this batch's yet.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p1"), live("r1"), user("p2"), live("r2")],
      parsedTurns: [
        user("p1"),
        asst({ id: "a1", duration_ms: 100 }),
        user("p2"),
        asst({ id: "b1", duration_ms: 200 }),
        user("p3"),
        asst({ id: "c1", duration_ms: 400 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({ 1: 100, 3: 200 })
    // The other client's prompt closes the tab's last round on disk, so both
    // replies are whole there and named.
    expect(patches.map((patch) => patch.source_turn_id)).toEqual(["a1", "b1"])
  })

  it("folds the parse's leading rounds into a reply with no prompt on this side", () => {
    // The sub-agent adopt path: the local reply has no user turn before it,
    // and the (unwindowed) parse is the child's whole transcript. The flat
    // alignment summed all of it into that reply; so does this.
    const patches = computeTurnMetadataPatches({
      localTurns: [live("adopted")],
      parsedTurns: [
        user("kickoff"),
        asst({ id: "s0", duration_ms: 1000 }),
        asst({
          id: "s1",
          duration_ms: 2000,
          completed_at: "2026-01-01T00:01:00Z",
        }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: false,
    })

    expect(patches).toEqual([
      {
        index: 0,
        duration_ms: 3000,
        usage: undefined,
        model: undefined,
        completed_at: "2026-01-01T00:01:00Z",
        source_turn_id: undefined,
      },
    ])
  })

  it("aligns a viewer batch whose first prompt deduped against the detail", () => {
    // The echo of the prompt the viewer attached during deduped against the
    // persisted copy, so `localTurns` opens on the reply — and the window
    // opens right after that prompt too.
    const patches = computeTurnMetadataPatches({
      localTurns: [live("r1"), user("p2"), live("r2")],
      parsedTurns: [
        asst({ id: "a1", duration_ms: 100 }),
        asst({ id: "a2", duration_ms: 200 }),
        user("p2"),
        asst({ id: "b1", duration_ms: 300 }),
        asst({ id: "b2", duration_ms: 400 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({ 0: 300, 2: 700 })
  })

  it("pairs from the end when the parse may still hold history at its front", () => {
    // A batch captured with no detail loaded (a tab kept hidden since the
    // workspace restored) has no boundary, so the sync reads the whole
    // transcript. None of that history belongs to the batch's reply — the
    // flat alignment summed all of it in.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("r")],
      parsedTurns: [
        asst({ id: "out-of-turn", duration_ms: 60_000 }),
        ...HISTORY,
        user("p"),
        asst({ id: "n0", duration_ms: 400 }),
        asst({ id: "n1", duration_ms: 600 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: false,
    })

    expect(durations(patches)).toEqual({ 1: 1000 })
  })

  it("drops an out-of-turn reply the window holds ahead of the batch's prompt", () => {
    // A reply Claude Code started on its own between the detail load and the
    // send lands past the boundary, in front of the prompt. It is nobody's
    // reply in this tab: round 0 is empty on the local side.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("r")],
      parsedTurns: [
        asst({ id: "out-of-turn", duration_ms: 60_000 }),
        user("p"),
        asst({ id: "n0", duration_ms: 400 }),
        asst({ id: "n1", duration_ms: 600 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(durations(patches)).toEqual({ 1: 1000 })
  })

  it("names a closed round, not the tail, when the parse holds more turns than this session streamed", () => {
    // Locals [A, B] against parsed [A, B1, B2]: a flat mapping would put A
    // onto B1 and fork past A's own reply AND the prompt after it. Paired
    // round by round, A is A — closed by the prompt after it. B's round is
    // the tail and stays unnamed: whether B2 is B's or an out-of-turn record
    // nothing yet says. The stats land round by round.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("pa"), live("A"), user("pb"), live("B")],
      parsedTurns: [
        user("pa"),
        asst({ id: "A", duration_ms: 100, usage: usage(1) }),
        user("pb"),
        asst({ id: "B1", duration_ms: 200, usage: usage(2) }),
        asst({ id: "B2", duration_ms: 300, usage: usage(3) }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches.map((patch) => patch.source_turn_id)).toEqual([
      "A",
      undefined,
    ])
    expect(durations(patches)).toEqual({ 1: 100, 3: 500 })
  })

  it("names nothing when an out-of-turn reply lands after the streamed one", () => {
    // Locals [B]; a Claude async sub-agent appended its own assistant reply C
    // after B, so the parse is [B, C] and ends on an assistant turn. Treating
    // the parse tail as "the reply that just completed" would name B with C's
    // id and fork from B at C.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("B")],
      parsedTurns: [
        user("p"),
        asst({ id: "B", duration_ms: 100, usage: usage(1) }),
        asst({ id: "C", duration_ms: 200, usage: usage(2) }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches.map((patch) => patch.source_turn_id)).toEqual([undefined])
  })

  it("emits no patch when the parse has not caught up to the new reply", () => {
    // The turn completed but the transcript hasn't flushed the new reply yet:
    // the parse only has the 3 historical turns (and at most the new prompt).
    // Rather than mapping the new local turn onto the last historical parsed
    // turn (the original bug — a non-null usage there also suppressed the
    // retry, locking a wrong value), emit nothing so the caller's retry picks
    // up the complete parse.
    for (const parsedTurns of [HISTORY, [...HISTORY, user("p")]]) {
      const patches = computeTurnMetadataPatches({
        localTurns: [user("p"), live("live")],
        parsedTurns,
        persistedAssistantCount: 3,
        parseOpensAtBatch: false,
      })
      expect(patches).toEqual([])
    }
  })

  it("maps each resumed reply to its own parsed turn (second reply onward)", () => {
    // Two prompts after resume: localTurns = [u1, a1, u2, a2].
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p1"), live("l1"), user("p2"), live("l2")],
      parsedTurns: [
        user("u0"),
        asst({ id: "h0", duration_ms: 5000 }),
        user("u1"),
        asst({ id: "h1", duration_ms: 7000 }),
        user("p1"),
        asst({ id: "a1", duration_ms: 111, usage: usage(11) }),
        user("p2"),
        asst({ id: "a2", duration_ms: 222, usage: usage(22) }),
      ],
      persistedAssistantCount: 2,
      parseOpensAtBatch: false,
    })

    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: 111,
        usage: usage(11),
        model: undefined,
        completed_at: undefined,
        source_turn_id: "a1",
      },
      {
        index: 3,
        duration_ms: 222,
        usage: usage(22),
        model: undefined,
        completed_at: undefined,
        source_turn_id: undefined,
      },
    ])
  })

  it("head-aligns a lagging parse so a later reply never inherits earlier stats", () => {
    // Two prompts after resume (localTurns = [u1, a1, u2, a2]) but the reparse
    // only has a1 yet (a2 not flushed). Tail-aligning would map a1's parse
    // onto a2 and — with first-write-wins metadata — lock a1's duration/tokens
    // onto the second reply. a1 gets its own stats; a2 none. u2 on disk
    // closes a1's round (agents write the prompt before the reply), so a1 is
    // named.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p1"), live("l1"), user("p2"), live("l2")],
      parsedTurns: [
        user("u0"),
        asst({ id: "h0", duration_ms: 5000 }),
        user("u1"),
        asst({ id: "h1", duration_ms: 7000 }),
        user("p1"),
        asst({ id: "a1", duration_ms: 111, usage: usage(11) }),
        user("p2"),
      ],
      persistedAssistantCount: 2,
      parseOpensAtBatch: false,
    })

    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: 111,
        usage: usage(11),
        model: undefined,
        completed_at: undefined,
        source_turn_id: "a1",
      },
    ])
  })

  it("names a split reply by its round while the transcript ends on the next prompt", () => {
    // Reply A split three ways AND reply B not flushed: locals [A,B] meet
    // parsed [A1,A2,A3] at a flat offset of 1, where B would look like the
    // tail and be named "A3". Paired by round, A is the round B's prompt
    // closes, so A takes A3 — its last record, where a reopened conversation
    // forks from it — and B's round, not on disk yet, gets nothing.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("pa"), live("A"), user("pb"), live("B")],
      parsedTurns: [
        user("pa"),
        asst({ id: "A1", duration_ms: 100, usage: usage(1) }),
        asst({ id: "A2", duration_ms: 200, usage: usage(2) }),
        asst({ id: "A3", duration_ms: 300, usage: usage(3) }),
        user("pb"),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches.map((patch) => patch.source_turn_id)).toEqual(["A3"])
    expect(durations(patches)).toEqual({ 1: 600 })
  })

  it("names every round a later prompt closes, however the parse ends", () => {
    // Another client's prompt pc follows B on disk: both rounds are closed,
    // so the transcript ending on that prompt changes nothing.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("pa"), live("A"), user("pb"), live("B")],
      parsedTurns: [
        user("pa"),
        asst({ id: "A1", duration_ms: 100 }),
        user("pb"),
        asst({ id: "B1", duration_ms: 200 }),
        user("pc"),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(patches.map((patch) => patch.source_turn_id)).toEqual(["A1", "B1"])
  })

  it("names each reply's last turn after its own round when the splits differ", () => {
    // The live stream split the first reply in two and the parser split the
    // second in two: three turns a side. Mapped straight across, the first
    // reply's last turn would be named after the second reply's first
    // sub-turn, and "fork from here" on it would keep half of the second
    // reply. By round, the first reply's last turn takes its own round's
    // last record; the second reply is the tail. The stats land in their own
    // rounds.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        user("p1"),
        live("r1-a"),
        live("r1-b"),
        user("p2"),
        live("r2"),
      ],
      parsedTurns: [
        user("p1"),
        asst({ id: "a1", duration_ms: 100 }),
        user("p2"),
        asst({ id: "b1", duration_ms: 200 }),
        asst({ id: "b2", duration_ms: 300 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches.map((patch) => [patch.index, patch.source_turn_id])).toEqual(
      [
        [1, undefined],
        [2, "a1"],
        [4, undefined],
      ]
    )
    expect(durations(patches)).toEqual({ 1: 100, 4: 500 })
  })

  it("names a turn the parser recorded with no stats of its own", () => {
    // The reported "fork from here" bug. A turn produced in this session is
    // named `live-<conv>-<msg>`, which the backend cannot resolve against its
    // own parse — so forking from it silently forked at the TAIL and the new
    // session came out identical to its parent. The parser's name has to reach
    // the local turn, and it has to reach it even when the parsed turn carries
    // no usage/duration at all (a plain codex reply does not), or the guard
    // that skips empty patches would drop the one field that matters.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("live"), user("p2"), live("live-2")],
      parsedTurns: [
        user("p"),
        asst({ id: "turn-3" }),
        user("p2"),
        asst({ id: "turn-5" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })

    expect(patches).toEqual([
      {
        index: 1,
        duration_ms: undefined,
        usage: undefined,
        model: undefined,
        completed_at: undefined,
        source_turn_id: "turn-3",
      },
    ])
  })

  it("clamps an over-count boundary instead of slicing past the parse", () => {
    // Defensive: if `detail` momentarily reports more assistant turns than the
    // fresh parse (e.g. a transient in-flight partial), the clamp keeps the
    // slice empty rather than going negative — no patch, safe retry.
    const patches = computeTurnMetadataPatches({
      localTurns: [user("p"), live("live")],
      parsedTurns: [user("p"), asst({ id: "n0", duration_ms: 400 })],
      persistedAssistantCount: 5,
      parseOpensAtBatch: false,
    })

    expect(patches).toEqual([])
  })
})

// The boundary `syncTurnMetadata` feeds into the helper above is the session's
// `historyAssistantBaseline`, snapshotted from settled `detail` when a batch
// begins — NOT read from `detail` at backfill time (which can be a mid-stream
// snapshot carrying this reply's own partial, or one that has already folded an
// earlier current-session reply into history). These tests pin that capture.

const CID = 4242

function detailWith(
  turns: MessageTurn[],
  inFlightUserTurnId?: string
): DbConversationDetail {
  return {
    summary: {
      id: CID,
      title: null,
      agent_type: "codex",
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    },
    turns,
    in_flight_user_turn_id: inFlightUserTurnId ?? null,
  } as unknown as DbConversationDetail
}

function seedDetail(turns: MessageTurn[], inFlightUserTurnId?: string) {
  // Seed `detail` the way a settled/mid-stream load leaves it, then read back
  // the captured baseline.
  useConversationRuntimeStore.setState((s) => {
    const byId = new Map(s.byConversationId)
    const cur = byId.get(CID)
    const base = cur ?? {
      conversationId: CID,
      externalId: null,
      dbConversationId: null,
      detail: null,
      detailLoading: false,
      detailError: null,
      acpLoadError: null,
      localTurns: [],
      backgroundTurns: [],
      pendingBackgroundSettlements: [],
      pendingCancelledTurnReports: null,
      optimisticTurns: [],
      liveMessage: null,
      syncState: "idle" as const,
      activeTurnToken: null,
      lastTurnOwned: false,
      liveOwnsActiveTurn: false,
      delegationKickoffText: null,
      sessionStats: null,
      historyAssistantBaseline: null,
      batchBoundaryIndex: null,
      batchBoundaryPrefixHash: null,
      loadingOlderTurns: false,
      olderTurnsPrependEpoch: 0,
      pendingOutOfTurnContent: false,
      pendingCleanup: false,
    }
    byId.set(CID, {
      ...base,
      detail: detailWith(turns, inFlightUserTurnId),
    })
    return { byConversationId: byId }
  })
}

function baseline(): number | null {
  return (
    useConversationRuntimeStore.getState().byConversationId.get(CID)
      ?.historyAssistantBaseline ?? null
  )
}

describe("historyAssistantBaseline capture", () => {
  afterEach(() => resetConversationRuntimeStore())

  it("snapshots the settled-history assistant count on the first prompt of a batch", () => {
    seedDetail([user("u0"), asst({ id: "a0" }), user("u1"), asst({ id: "a1" })])
    useConversationRuntimeStore
      .getState()
      .actions.appendOptimisticTurn(CID, user("new"), "tok-1")
    expect(baseline()).toBe(2)
  })

  it("does not move the baseline on a follow-up prompt in the same batch", () => {
    seedDetail([asst({ id: "a0" })])
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, user("u1"), "tok-1")
    expect(baseline()).toBe(1)
    // completeTurn promotes the prompt into localTurns, so the batch is now
    // "in flight" with a non-empty buffer.
    actions.completeTurn(CID, {
      id: "live-1",
      role: "assistant",
      content: [],
      startedAt: 0,
    })
    // The next prompt is a follow-up in the same batch (localTurns non-empty),
    // so the batch-start baseline (1) must NOT be recomputed.
    useConversationRuntimeStore
      .getState()
      .actions.appendOptimisticTurn(CID, user("u2"), "tok-2")
    expect(baseline()).toBe(1)
  })

  it("captures 0 for a fresh conversation with no history", () => {
    // A fresh chat streams under a virtual (negative) runtime id until its
    // first send creates the row, and has no detail: boundary 0 → the reparse
    // treats the whole parse as this session's, correct when there is no
    // history.
    const DRAFT = -CID
    useConversationRuntimeStore
      .getState()
      .actions.appendOptimisticTurn(DRAFT, user("first"), "tok-1")
    const session = useConversationRuntimeStore
      .getState()
      .byConversationId.get(DRAFT)
    expect(session?.historyAssistantBaseline).toBe(0)
    expect(session?.batchBoundaryIndex).toBe(0)
  })

  it("claims no boundary for a persisted conversation whose detail never loaded", () => {
    // A tab kept hidden since the workspace restored loads its detail only
    // when first shown, so a prompt reaching it (the owner's queue, or another
    // client's echo) finds history it has not read. Claiming index 0 would
    // put that whole history at the front of the batch.
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, user("first"), "tok-1")
    expect(baseline()).toBeNull()
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(CID)
        ?.batchBoundaryIndex
    ).toBeNull()

    resetConversationRuntimeStore()
    useConversationRuntimeStore
      .getState()
      .actions.appendViewerUserTurn(CID, user("from-other-client"))
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(CID)
        ?.batchBoundaryIndex
    ).toBeNull()
  })

  it("captures the baseline on a co-controller's echoed prompt, not just the owner send", () => {
    // A viewer/co-controller receives another client's prompt via
    // APPEND_VIEWER_USER_TURN (no optimistic send of its own). Its reply is
    // still a disjoint batch reaching syncTurnMetadata, so the boundary must be
    // captured here too — otherwise `?? 0` folds history into the reply.
    seedDetail([user("u0"), asst({ id: "a0" })])
    useConversationRuntimeStore
      .getState()
      .actions.appendViewerUserTurn(CID, user("from-other-client"))
    expect(baseline()).toBe(1)
  })

  it("captures on a viewer prompt DEDUPED by the backend stamp, excluding the partial", () => {
    // Viewer attaches mid-stream: `detail` already holds the in-flight prompt
    // (backend-stamped) plus a persisted PARTIAL reply (OpenCode/Gemini shape).
    // The exact-id dedup fires, but the boundary must still be captured — and
    // count only the assistants BEFORE the in-flight prompt (1 history reply),
    // excluding the partial that follows it.
    seedDetail(
      [user("u0"), asst({ id: "a0" }), user("p1"), asst({ id: "partial" })],
      "p1"
    )
    useConversationRuntimeStore.getState().actions.appendViewerUserTurn(
      CID,
      // Same id as the stamped in-flight prompt → exact-id dedup path.
      user("p1")
    )
    expect(baseline()).toBe(1)
  })

  it("captures on a viewer prompt DEDUPED by trailing-user content match", () => {
    // Claude/Codex mid-stream shape: `detail` ends at the in-flight prompt (no
    // partial). The content-dedup guard fires (trailing user turn matches), but
    // the boundary must still be captured — all history assistants precede it.
    seedDetail([user("u0"), asst({ id: "a0" }), user("p1")])
    useConversationRuntimeStore
      .getState()
      // A different id but empty-blocks content matches the trailing user turn.
      .actions.appendViewerUserTurn(CID, user("echo-of-p1"))
    expect(baseline()).toBe(1)
  })

  it("ignores a STALE in-flight marker on an owner send (counts the prior reply as history)", () => {
    // `detail` carries a stale `in_flight_user_turn_id = p1` left over from a
    // COMPLETED prior turn [.. p1, a1]. A brand-new owner send must NOT trust
    // it: a1 is history, so the boundary is 2 (a0 + a1), not 1. Trusting the
    // marker would drop a1 and fold its usage/duration into the new reply.
    seedDetail(
      [user("u0"), asst({ id: "a0" }), user("p1"), asst({ id: "a1" })],
      "p1"
    )
    useConversationRuntimeStore
      .getState()
      .actions.appendOptimisticTurn(CID, user("brand-new"), "tok-1")
    expect(baseline()).toBe(2)
  })

  it("ignores a stale marker for a DISTINCT viewer prompt too", () => {
    // Same stale-marker detail, but a distinct viewer prompt (not the marker's
    // id, content doesn't match the trailing assistant) → appends → all history.
    seedDetail(
      [user("u0"), asst({ id: "a0" }), user("p1"), asst({ id: "a1" })],
      "p1"
    )
    useConversationRuntimeStore
      .getState()
      .actions.appendViewerUserTurn(CID, user("different-prompt"))
    expect(baseline()).toBe(2)
  })
})

describe("computeTurnMetadataPatches — a user turn's rewind point", () => {
  function prompt(id: string, text: string, agentId?: string): MessageTurn {
    return {
      id,
      role: "user",
      blocks: [{ type: "text", text }],
      timestamp: "2026-01-01T00:00:00Z",
      ...(agentId ? { agent_message_id: agentId } : {}),
    }
  }
  const local = [
    prompt("optimistic-1", "first question"),
    live("live-1"),
    prompt("optimistic-2", "second  question"),
    live("live-2"),
  ]
  const parsed = [
    prompt("turn-6", "first question", "uuid-1"),
    asst({ id: "turn-7" }),
    prompt("turn-8", "second question", "uuid-2"),
    asst({ id: "turn-9" }),
  ]
  const userPatches = (
    patches: ReturnType<typeof computeTurnMetadataPatches>
  ) => patches.filter((p) => p.agent_message_id !== undefined)

  it("names every prompt of the batch when the parse holds exactly them", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: local,
      parsedTurns: parsed,
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(userPatches(patches)).toEqual([
      { index: 0, source_turn_id: "turn-6", agent_message_id: "uuid-1" },
      { index: 2, source_turn_id: "turn-8", agent_message_id: "uuid-2" },
    ])
  })

  it("names only the prompt whose text matches when another reads differently on disk", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: local,
      parsedTurns: [
        parsed[0],
        parsed[1],
        prompt("turn-8", "other", "uuid-2"),
        parsed[3],
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    // The second pairs by position (its round is still the second), which
    // is enough for its reply's stats but not for an edit point.
    expect(userPatches(patches)).toEqual([
      { index: 0, source_turn_id: "turn-6", agent_message_id: "uuid-1" },
    ])
  })

  it("names nothing when the parser dropped a repeat of a prompt", () => {
    // codex drops a prompt repeated within two minutes and files its reply
    // under the first: the first reply's parsed round ends in the second
    // reply, and which copy is on disk no text can say.
    const repeat = [
      local[0],
      local[1],
      prompt("optimistic-2", "first question"),
      local[3],
    ]
    const patches = computeTurnMetadataPatches({
      localTurns: repeat,
      parsedTurns: [parsed[0], parsed[1], parsed[3]],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(patches.filter((p) => p.source_turn_id !== undefined)).toEqual([])
  })

  it("names none on a parse not cut at the batch", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: local,
      parsedTurns: parsed,
      persistedAssistantCount: 0,
      parseOpensAtBatch: false,
    })
    expect(userPatches(patches)).toEqual([])
  })

  it("names a prompt stopped before the agent answered (#1576)", () => {
    // The transcript ends on the prompt itself: no reply will ever follow it.
    const patches = computeTurnMetadataPatches({
      localTurns: local.slice(0, 3),
      parsedTurns: parsed.slice(0, 3),
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(userPatches(patches)).toEqual([
      { index: 0, source_turn_id: "turn-6", agent_message_id: "uuid-1" },
      { index: 2, source_turn_id: "turn-8", agent_message_id: "uuid-2" },
    ])
  })

  it("leaves a prompt the transcript does not hold yet unnamed", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: local.slice(0, 3),
      parsedTurns: parsed.slice(0, 2),
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(userPatches(patches)).toEqual([
      { index: 0, source_turn_id: "turn-6", agent_message_id: "uuid-1" },
    ])
  })

  it("does not take another client's prompt for a stopped one that reads the same", () => {
    // This tab's was stopped before the agent wrote it down. The other
    // client's arrives here as a turn of its own, so one copy on disk
    // stands for neither.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("optimistic-1", "continue"),
        prompt("viewer-1", "continue"),
        live("live-1"),
      ],
      parsedTurns: [
        prompt("turn-6", "continue", "uuid-theirs"),
        asst({ id: "turn-7" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(userPatches(patches)).toEqual([])
  })

  it("does not take an earlier prompt's id for a stopped repeat of it", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("optimistic-1", "continue"),
        live("live-1"),
        prompt("optimistic-2", "continue"),
      ],
      parsedTurns: [
        prompt("turn-6", "continue", "uuid-1"),
        asst({ id: "turn-7" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(userPatches(patches)).toEqual([])
  })
})

describe("computeTurnMetadataPatches — a tab's replies get their names", () => {
  function prompt(id: string, text: string, agentId?: string): MessageTurn {
    return {
      id,
      role: "user",
      blocks: [{ type: "text", text }],
      timestamp: "2026-01-01T00:00:00Z",
      ...(agentId ? { agent_message_id: agentId } : {}),
    }
  }
  const names = (patches: ReturnType<typeof computeTurnMetadataPatches>) =>
    Object.fromEntries(
      patches
        .filter((p) => p.source_turn_id !== undefined)
        .map((p) => [p.index, p.agent_message_id ?? p.source_turn_id])
    )

  it("names every closed reply and every prompt whatever the sub-turn splits", () => {
    // The long-standing bug: a reply streamed in this tab is split into
    // sub-turns differently from the parse (here two live against three
    // parsed, then one against two), so naming waited for counts that never
    // agree — "fork from here" stayed greyed out as not ready and "edit" was
    // missing until the conversation was reopened.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "first"),
        live("l-1a"),
        live("l-1b"),
        prompt("o-2", "second"),
        live("l-2"),
      ],
      parsedTurns: [
        prompt("turn-1", "first", "uuid-1"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        asst({ id: "turn-4" }),
        prompt("turn-5", "second", "uuid-2"),
        asst({ id: "turn-6" }),
        asst({ id: "turn-7" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    // The first reply forks at its round's last record (as a reopened
    // conversation does); the newest reply is the thread's tail.
    expect(names(patches)).toEqual({ 0: "uuid-1", 2: "turn-4", 3: "uuid-2" })
  })

  it("skips a round the agent answered itself and never wrote down", () => {
    // Antigravity answers a bare `/usage` itself: the tab holds its round,
    // the transcript does not. Paired by position, `/usage` took the next
    // reply's stats and that reply got none.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "hi"),
        live("l-1"),
        prompt("o-2", "/usage"),
        live("l-usage"),
        prompt("o-3", "next"),
        live("l-3"),
      ],
      parsedTurns: [
        prompt("turn-1", "hi", "uuid-1"),
        asst({ id: "turn-2", duration_ms: 100 }),
        asst({ id: "turn-3", duration_ms: 200 }),
        prompt("turn-4", "next", "uuid-3"),
        asst({ id: "turn-5", duration_ms: 400 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(durations(patches)).toEqual({ 1: 300, 5: 400 })
    expect(names(patches)).toEqual({ 0: "uuid-1", 1: "turn-3", 4: "uuid-3" })
  })

  it("waits for a recorded prompt before naming a reply an unwritten round follows", () => {
    // `/usage` right after a reply: the transcript ends on that reply, which
    // may yet be only part of it (a transcript behind looks the same), and a
    // name is never replaced. The prompt is named; the reply once a prompt
    // the agent records follows it.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "hi"),
        live("l-1"),
        prompt("o-2", "/usage"),
        live("l-usage"),
      ],
      parsedTurns: [
        prompt("turn-1", "hi", "uuid-1"),
        asst({ id: "turn-2", duration_ms: 100 }),
        asst({ id: "turn-3", duration_ms: 200 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(durations(patches)).toEqual({ 1: 300 })
    expect(names(patches)).toEqual({ 0: "uuid-1" })
  })

  it("pairs by position, naming replies but no prompt, when the parser words prompts differently", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "look"),
        live("l-1"),
        prompt("o-2", "again"),
        live("l-2"),
      ],
      parsedTurns: [
        prompt("turn-1", "look [image]", "uuid-1"),
        asst({ id: "turn-2", duration_ms: 100 }),
        prompt("turn-3", "again [image]", "uuid-2"),
        asst({ id: "turn-4", duration_ms: 200 }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(durations(patches)).toEqual({ 1: 100, 3: 200 })
    expect(names(patches)).toEqual({ 1: "turn-2" })
  })
})

describe("computeTurnMetadataPatches — where a pairing cannot tell", () => {
  function prompt(id: string, text: string, agentId?: string): MessageTurn {
    return {
      id,
      role: "user",
      blocks: [{ type: "text", text }],
      timestamp: "2026-01-01T00:00:00Z",
      ...(agentId ? { agent_message_id: agentId } : {}),
    }
  }
  const named = (patches: ReturnType<typeof computeTurnMetadataPatches>) =>
    patches.filter((p) => p.source_turn_id !== undefined)

  it("names nothing when a prompt the parse lacks repeats an earlier one", () => {
    // codex drops a prompt repeated within two minutes, not only right after
    // its twin: A, B, A files the second A's reply under B.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "A"),
        live("l-1"),
        prompt("o-2", "B"),
        live("l-2"),
        prompt("o-3", "A"),
        live("l-3"),
      ],
      parsedTurns: [
        prompt("turn-1", "A", "uuid-1"),
        asst({ id: "turn-2" }),
        prompt("turn-3", "B", "uuid-2"),
        asst({ id: "turn-4" }),
        asst({ id: "turn-5" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches)).toEqual([])
  })

  it("names no prompt when identical prompts leave one without a record", () => {
    // The same words at 0 s, 30 s and 180 s: the parse keeps the first and
    // the third. Either of the tab's later two could be the one on disk.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "go"),
        live("l-1"),
        prompt("o-2", "go"),
        live("l-2"),
        prompt("o-3", "go"),
        live("l-3"),
      ],
      parsedTurns: [
        prompt("turn-1", "go", "uuid-1"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        prompt("turn-4", "go", "uuid-3"),
        asst({ id: "turn-5" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches)).toEqual([])
  })

  it("keeps a reply's name when another client's prompt lands after a skipped round", () => {
    // [/usage, A, B] in the tab. A later read also holds another client's
    // prompt C; pairing by position would hand `/usage` A's round and A B's.
    const localTurns = [
      prompt("o-0", "/usage"),
      live("l-usage"),
      prompt("o-1", "A"),
      live("l-a"),
      prompt("o-2", "B"),
      live("l-b"),
    ]
    const before = [
      prompt("turn-1", "A", "uuid-a"),
      asst({ id: "turn-2", duration_ms: 100 }),
      prompt("turn-3", "B", "uuid-b"),
    ]
    const after = [
      ...before,
      asst({ id: "turn-4", duration_ms: 200 }),
      prompt("turn-5", "C", "uuid-c"),
    ]
    for (const parsedTurns of [before, after]) {
      const patches = computeTurnMetadataPatches({
        localTurns,
        parsedTurns,
        persistedAssistantCount: 0,
        parseOpensAtBatch: true,
      })
      const byIndex = Object.fromEntries(
        named(patches).map((p) => [p.index, p.source_turn_id])
      )
      expect(byIndex[3]).toBe("turn-2")
      expect(byIndex[1]).toBeUndefined()
    }
  })

  it("names no prompt when repeats are matched past a reworded one", () => {
    // "go" at 0 s, 30 s and 180 s, then another client's prompt C: the parse
    // keeps go₁, go₃ and C. Matched by text, the tab's second "go" lines up
    // with go₃ and its third with C, and every prompt looks paired.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "go"),
        live("l-1"),
        prompt("o-2", "go"),
        live("l-2"),
        prompt("o-3", "go"),
        live("l-3"),
      ],
      parsedTurns: [
        prompt("turn-1", "go", "uuid-1"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        prompt("turn-4", "go", "uuid-3"),
        asst({ id: "turn-5" }),
        prompt("turn-6", "C", "uuid-c"),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches)).toEqual([])
  })

  it("names no prompt when equal repeat counts hide an unmatched copy", () => {
    // [go₁, go₂, go₃, B] in the tab; codex dropped go₂ and another client
    // sent go₄ after B: three "go" a side, but go₂ would pair with go₃.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "go"),
        live("l-1"),
        prompt("o-2", "go"),
        live("l-2"),
        prompt("o-3", "go"),
        live("l-3"),
        prompt("o-4", "B"),
        live("l-4"),
      ],
      parsedTurns: [
        prompt("turn-1", "go", "uuid-1"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        prompt("turn-4", "go", "uuid-3"),
        asst({ id: "turn-5" }),
        prompt("turn-6", "B", "uuid-b"),
        asst({ id: "turn-7" }),
        prompt("turn-8", "go", "uuid-4"),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches)).toEqual([])
  })

  it("pairs no two prompts by position after the last match", () => {
    // [A, /usage, image-only] in the tab; on disk A, the image (no text) and
    // another client's prompt C with no reply yet. Two to two after A reads
    // the same as two reworded prompts, so neither pairs.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "A"),
        live("l-a"),
        prompt("o-2", "/usage"),
        live("l-usage"),
        prompt("o-3", "Attached 1 attachment"),
        live("l-image"),
      ],
      parsedTurns: [
        prompt("turn-1", "A"),
        asst({ id: "turn-2", duration_ms: 100 }),
        prompt("turn-3", ""),
        asst({ id: "turn-4", duration_ms: 500, model: "m" }),
        prompt("turn-5", "C"),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(durations(patches)).toEqual({ 1: 100 })
  })

  it("names nothing on a transcript that may hold only part of a reply", () => {
    // Rounds A and B done in the tab; the read holds A and the first of A's
    // records, and ends on it. A name is never replaced, so A waits for B's
    // prompt to close its round.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "A"),
        live("l-a"),
        prompt("o-2", "B"),
        live("l-b"),
      ],
      parsedTurns: [prompt("turn-1", "A", "uuid-a"), asst({ id: "turn-2" })],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(
      named(patches).filter((p) => p.agent_message_id === undefined)
    ).toEqual([])
  })

  it("gives a round the agent never wrote down no stats, even beside an image-only prompt", () => {
    // An image-only prompt reads "Attached 1 attachment" in the tab and has
    // no text on disk, so nothing anchors `/usage` either: one record for two
    // prompts says nothing about which is which.
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "/usage"),
        live("l-usage"),
        prompt("o-2", "Attached 1 attachment"),
        live("l-image"),
      ],
      parsedTurns: [
        prompt("turn-1", "", "uuid-1"),
        asst({ id: "turn-2", duration_ms: 500, model: "m" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(patches).toEqual([])
  })

  it("forks a reply from its last record before a compaction that ends it", () => {
    const compaction = (id: string): MessageTurn =>
      asst({
        id,
        blocks: [
          {
            type: "tool_use",
            tool_use_id: `${id}-call`,
            tool_name: "compact",
            input_preview: null,
            meta: { contextCompaction: { version: 1 } },
          },
        ],
      })
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "A"),
        live("l-1"),
        prompt("o-2", "B"),
        live("l-2"),
      ],
      parsedTurns: [
        prompt("turn-1", "A"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        compaction("turn-4"),
        prompt("turn-5", "B"),
        asst({ id: "turn-6" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches).map((p) => [p.index, p.source_turn_id])).toEqual([
      [1, "turn-3"],
    ])
  })

  it("names each run of a round that a failed attempt's line splits", () => {
    const patches = computeTurnMetadataPatches({
      localTurns: [
        prompt("o-1", "A"),
        live("l-1"),
        system("err-l"),
        live("l-2"),
        prompt("o-2", "B"),
        live("l-3"),
      ],
      parsedTurns: [
        prompt("turn-1", "A"),
        asst({ id: "turn-2" }),
        asst({ id: "turn-3" }),
        system("turn-4"),
        asst({ id: "turn-5" }),
        prompt("turn-6", "B"),
        asst({ id: "turn-7" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(named(patches).map((p) => [p.index, p.source_turn_id])).toEqual([
      [1, "turn-3"],
      [3, "turn-5"],
    ])
  })
})

describe("truncateAtTurn — an edited message's cut", () => {
  afterEach(() => resetConversationRuntimeStore())

  function userWithId(id: string, agentId: string): MessageTurn {
    return { ...user(id), agent_message_id: agentId }
  }
  const SIX = () => [
    userWithId("turn-0", "uuid-0"),
    asst({ id: "turn-1" }),
    userWithId("turn-2", "uuid-2"),
    asst({ id: "turn-3" }),
    userWithId("turn-4", "uuid-4"),
    asst({ id: "turn-5" }),
  ]
  const session = () =>
    useConversationRuntimeStore.getState().byConversationId.get(CID)

  it("cuts the history at the message and re-anchors the edited send on what is left", () => {
    seedDetail(SIX())
    const { actions } = useConversationRuntimeStore.getState()
    // The edited prompt went out (optimistic) before the cut: anchored on the
    // full history first…
    actions.appendOptimisticTurn(CID, user("optimistic-new"), "tok-1")
    expect(baseline()).toBe(3)
    expect(
      actions.truncateAtTurn(CID, {
        turnId: "turn-2",
        agentMessageId: "uuid-2",
        keepFromTurnId: "optimistic-new",
        staleLiveTurnIds: [],
      })
    ).toBe(true)
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
    ])
    // …then on the cut history: one reply before it, not three.
    expect(baseline()).toBe(1)
    expect(session()?.batchBoundaryIndex).toBe(2)
    expect(session()?.optimisticTurns.map((t) => t.id)).toEqual([
      "optimistic-new",
    ])
  })

  it("finds the message by the agent's id when a reload renamed it", () => {
    seedDetail(SIX())
    const { actions } = useConversationRuntimeStore.getState()
    expect(
      actions.truncateAtTurn(CID, {
        turnId: "optimistic-old",
        agentMessageId: "uuid-4",
        keepFromTurnId: "optimistic-new",
        staleLiveTurnIds: [],
      })
    ).toBe(true)
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
      "turn-2",
      "turn-3",
    ])
    // Nothing to cut at: nothing changes, and the caller is told.
    expect(
      actions.truncateAtTurn(CID, {
        turnId: "gone",
        agentMessageId: "gone",
        keepFromTurnId: "optimistic-new",
        staleLiveTurnIds: [],
      })
    ).toBe(false)
  })

  it("keeps the edited prompt and its reply when they completed before the cut", () => {
    seedDetail(SIX())
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, user("optimistic-new"), "tok-1")
    actions.completeTurn(CID, {
      id: "live-new",
      role: "assistant",
      content: [],
      startedAt: 0,
    })
    const local = session()?.localTurns.map((t) => t.id) ?? []
    expect(local).toContain("optimistic-new")
    actions.truncateAtTurn(CID, {
      turnId: "turn-2",
      agentMessageId: "uuid-2",
      keepFromTurnId: "optimistic-new",
      staleLiveTurnIds: [],
    })
    expect(session()?.localTurns.map((t) => t.id)).toEqual(
      local.slice(local.indexOf("optimistic-new"))
    )
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
    ])
  })

  it("cuts a live message, keeping the turns before it and their batch", () => {
    seedDetail([user("turn-0"), asst({ id: "turn-1" })])
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, user("optimistic-a"), "tok-1")
    actions.completeTurn(CID, {
      id: "live-a",
      role: "assistant",
      content: [],
      startedAt: 0,
    })
    actions.appendOptimisticTurn(CID, user("optimistic-b"), "tok-2")
    actions.completeTurn(CID, {
      id: "live-b",
      role: "assistant",
      content: [],
      startedAt: 0,
    })
    const before = session()
    const ids = before?.localTurns.map((t) => t.id) ?? []
    const cutAt = ids.indexOf("optimistic-b")
    expect(cutAt).toBeGreaterThan(0)
    actions.truncateAtTurn(CID, {
      turnId: "optimistic-b",
      agentMessageId: "uuid-b",
      keepFromTurnId: "optimistic-new",
      staleLiveTurnIds: [],
    })
    const after = session()
    expect(after?.localTurns.map((t) => t.id)).toEqual(ids.slice(0, cutAt))
    expect(after?.detail?.turns.map((t) => t.id)).toEqual(["turn-0", "turn-1"])
    expect(after?.historyAssistantBaseline).toBe(
      before?.historyAssistantBaseline
    )
  })

  it("does not take a reused positional id for the edited message", () => {
    // The parse already holds the replacement under the original's ordinal:
    // `turn-2`, but a different message (another agent id).
    seedDetail([
      userWithId("turn-0", "uuid-0"),
      asst({ id: "turn-1" }),
      userWithId("turn-2", "uuid-new"),
      asst({ id: "turn-3" }),
    ])
    const { actions } = useConversationRuntimeStore.getState()
    expect(
      actions.truncateAtTurn(CID, {
        turnId: "turn-2",
        agentMessageId: "uuid-2",
        keepFromTurnId: "optimistic-new",
        staleLiveTurnIds: [],
      })
    ).toBe(false)
    expect(session()?.detail?.turns).toHaveLength(4)
    // …and the next load re-anchors the batch instead.
    expect(session()?.rebaseBatchOnNextLoad).toBe(true)
  })

  it("drops a stale in-flight stamp on a turn that is not the new prompt", () => {
    const detail = [
      userWithId("turn-0", "uuid-0"),
      asst({ id: "turn-1" }),
      userWithId("turn-2", "uuid-2"),
      asst({ id: "turn-3" }),
      {
        ...userWithId("turn-4", "uuid-4"),
        blocks: [{ type: "text" as const, text: "C" }],
      },
      asst({ id: "turn-5" }),
    ]
    seedDetail(detail, "turn-4")
    const { actions } = useConversationRuntimeStore.getState()
    actions.truncateAtTurn(CID, {
      turnId: "turn-2",
      agentMessageId: "uuid-2",
      keepFromTurnId: "optimistic-new",
      staleLiveTurnIds: [],
    })
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
    ])
    expect(session()?.detail?.in_flight_user_turn_id).toBeNull()
  })

  it("keeps the new prompt when a reload already stamped it in flight", () => {
    seedDetail(
      [
        userWithId("turn-0", "uuid-0"),
        asst({ id: "turn-1" }),
        userWithId("turn-2", "uuid-2"),
        asst({ id: "turn-3" }),
        {
          ...userWithId("optimistic-new", "uuid-new"),
          blocks: [{ type: "text" as const, text: "edited" }],
        },
      ],
      // The backend stamps the in-flight prompt with its client message id.
      "optimistic-new"
    )
    const { actions } = useConversationRuntimeStore.getState()
    actions.truncateAtTurn(CID, {
      turnId: "turn-2",
      agentMessageId: "uuid-2",
      keepFromTurnId: "optimistic-new",
      staleLiveTurnIds: [],
    })
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
      "optimistic-new",
    ])
    expect(session()?.batchBoundaryIndex).toBe(3)
  })

  it("cuts the earlier copy when a mid-turn reload put the message in both places", () => {
    seedDetail([
      userWithId("turn-0", "uuid-0"),
      asst({ id: "turn-1" }),
      userWithId("turn-2", "uuid-2"),
    ])
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, userWithId("turn-2", "uuid-2"), "tok-1")
    actions.completeTurn(CID, {
      id: "live-2",
      role: "assistant",
      content: [],
      startedAt: 0,
    })
    actions.truncateAtTurn(CID, {
      turnId: "turn-2",
      agentMessageId: "uuid-2",
      keepFromTurnId: "optimistic-new",
      staleLiveTurnIds: [],
    })
    expect(session()?.detail?.turns.map((t) => t.id)).toEqual([
      "turn-0",
      "turn-1",
    ])
    expect(session()?.localTurns).toEqual([])
  })
})

describe("computeTurnMetadataPatches — a failed attempt the tab does not hold", () => {
  it("names no prompt when the parse's batch holds an error line the tab lacks", () => {
    const prompt = (id: string, agentId?: string): MessageTurn => ({
      id,
      role: "user",
      blocks: [{ type: "text", text: "look at this" }],
      timestamp: "2026-01-01T00:00:00Z",
      ...(agentId ? { agent_message_id: agentId } : {}),
    })
    // Prompt A failed before any reply and the retry B (same caption and
    // image) was folded into A by the parser's duplicate filter; a stale
    // reload dropped A from the tab.
    const patches = computeTurnMetadataPatches({
      localTurns: [prompt("optimistic-b"), live("live-b")],
      parsedTurns: [
        prompt("turn-6", "turn-a"),
        system("turn-7"),
        asst({ id: "turn-8" }),
      ],
      persistedAssistantCount: 0,
      parseOpensAtBatch: true,
    })
    expect(patches.filter((p) => p.agent_message_id !== undefined)).toEqual([])
  })
})

describe("markOptimisticUnsent — a send that never went out", () => {
  afterEach(() => resetConversationRuntimeStore())

  it("keeps the bubble, notes it, and forgets it once the bubble goes", () => {
    seedDetail([user("turn-0"), asst({ id: "turn-1" })])
    const { actions } = useConversationRuntimeStore.getState()
    actions.appendOptimisticTurn(CID, user("optimistic-a"), "tok-1")
    actions.markOptimisticUnsent(CID, "optimistic-a")
    // An id with no bubble is not recorded.
    actions.markOptimisticUnsent(CID, "optimistic-gone")
    let s = useConversationRuntimeStore.getState().byConversationId.get(CID)
    expect(s?.optimisticTurns.map((t) => t.id)).toEqual(["optimistic-a"])
    expect(s?.unsentOptimisticIds).toEqual(["optimistic-a"])
    actions.removeOptimisticTurn(CID, "optimistic-a")
    s = useConversationRuntimeStore.getState().byConversationId.get(CID)
    expect(s?.unsentOptimisticIds).toEqual([])
  })
})
