// The client transcript mirrors the Rust reducer
// (`codeg-acp/src/acp/session_state/transcript.rs`) rule for rule: these cases
// follow its tests (`transcript/tests.rs`), on the shared contract fixtures
// where one fits.

import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"

import {
  parseEventEnvelope,
  parseItem,
  parseTranscriptPage,
  parseTranscriptSnapshot,
  type AgentEvent,
  type AgentRequest,
  type EventEnvelope,
  type Item,
  type ItemStatus,
  type MoveMethod,
  type StopReason,
  type TextChannel,
  type TranscriptPage,
  type TranscriptSnapshot,
} from "@/lib/agent-contract"
import {
  accountLeftWith,
  agentOf,
  applyAgentEvent,
  applyAgentEvents,
  currentGoalStep,
  hadSeveralAgents,
  lastOutOfReach,
  mergeChanges,
  prependPage,
  replaceItem,
  runningTurnOf,
  sessionsOf,
  sessionStartsOf,
  transcriptFromSnapshot,
  turnOfItem,
  type ClientTranscript,
} from "@/stores/conversation-runtime/transcript"

const FIXTURE_DIR = resolve(
  process.cwd(),
  "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract"
)

function fixture(name: string): unknown {
  return JSON.parse(readFileSync(resolve(FIXTURE_DIR, `${name}.json`), "utf8"))
}

function snapshotFixture(name = "tail"): TranscriptSnapshot {
  const file = `transcript_snapshot.${name}`
  const snapshot = parseTranscriptSnapshot(fixture(file))
  if (!snapshot) throw new Error(file)
  return snapshot
}

function pageFixture(): TranscriptPage {
  const page = parseTranscriptPage(fixture("transcript_page.older"))
  if (!page) throw new Error("transcript_page.older")
  return page
}

function eventFixture(name: string): EventEnvelope {
  const envelope = parseEventEnvelope(fixture(name))
  if (!envelope) throw new Error(name)
  return envelope
}

const NOW = "2026-12-21T10:00:00Z"

// ---- helpers ---------------------------------------------------------------

function empty(connectionId: string | null = "conn-1"): ClientTranscript {
  return transcriptFromSnapshot({ seq: 0, session: {} }, connectionId)
}

/** `events` applied one by one on `t`, at seqs counting on from its own. */
function run(
  events: AgentEvent[],
  t: ClientTranscript = empty()
): ClientTranscript {
  let seq = t.seq
  return events.reduce(
    (current, event) => applyAgentEvent(current, event, ++seq, NOW),
    t
  )
}

function text(
  id: string,
  turn: string | null,
  status: ItemStatus,
  words: string
): Item {
  return {
    id,
    ...(turn ? { turn_id: turn } : {}),
    status,
    type: "assistant_text",
    text: words,
  }
}

function nestedText(id: string, parent: string, words: string): Item {
  return { ...text(id, null, "completed", words), parent_id: parent }
}

function user(id: string, turn: string | null, opId?: string): Item {
  return {
    id,
    ...(turn ? { turn_id: turn } : {}),
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [{ type: "text", text: "Why does this fail?" }],
    ...(opId ? { op_id: opId } : {}),
  }
}

function notice(id: string): Item {
  return {
    id,
    status: "completed",
    type: "notice",
    severity: "info",
    text: "Session started",
  } as Item
}

function toolCall(
  id: string,
  parent: string | null = null,
  subagent: string | null = null
): Item {
  return {
    id,
    ...(parent ? { parent_id: parent } : {}),
    status: "in_progress",
    type: "tool_call",
    name: "Bash",
    canonical: "shell",
    ...(subagent ? { subagent_ref: subagent } : {}),
  }
}

function subagent(id: string): Item {
  return { id, status: "in_progress", type: "subagent" }
}

function backgroundTask(
  id: string,
  parent: string | null,
  startedBy: string | null
): Item {
  return {
    id,
    ...(parent ? { parent_id: parent } : {}),
    status: "in_progress",
    type: "background_task",
    task_id: id,
    kind: "shell",
    name: "npm test",
    ...(startedBy ? { tool_call: startedBy } : {}),
  }
}

const upsert = (item: Item): AgentEvent => ({ type: "item.upsert", item })
const delta = (
  id: string,
  channel: TextChannel,
  from: number,
  words: string
): AgentEvent => ({
  type: "item.append_text",
  item_id: id,
  channel,
  from,
  text: words,
})
const output = (id: string, words: string, replace = false): AgentEvent => ({
  type: "item.append_output",
  item_id: id,
  text: words,
  ...(replace ? { replace: true } : {}),
})
const close = (id: string, status: ItemStatus): AgentEvent => ({
  type: "item.close",
  item_id: id,
  status,
})
const rebind = (from: string, to: string): AgentEvent => ({
  type: "item.rebind",
  from,
  to,
})
const started = (turn: string, attempt = 1): AgentEvent => ({
  type: "turn.started",
  turn_id: turn,
  attempt,
})
const completed = (
  turn: string,
  stopReason: StopReason = "end_turn"
): AgentEvent => ({
  type: "turn.completed",
  turn_id: turn,
  attempt: 1,
  stop_reason: stopReason,
})
const truncate = (id: string): AgentEvent => ({
  type: "thread.truncate",
  item_id: id,
})
const open = (request: AgentRequest): AgentEvent => ({
  type: "request.open",
  request,
})
const resolvedWith = (requestId: string, optionId: string): AgentEvent => ({
  type: "request.resolved",
  request_id: requestId,
  answer: { type: "option", option_id: optionId },
  origin: { type: "user" },
})
const withdrawn = (requestId: string): AgentEvent => ({
  type: "request.withdrawn",
  request_id: requestId,
  cause: "agent_withdrew",
})

function approval(
  requestId: string,
  itemId: string | null,
  title: string
): AgentRequest {
  return {
    request_id: requestId,
    ...(itemId ? { item_id: itemId } : {}),
    response_route: "live",
    type: "approval",
    subject: "tool",
    title,
    options: [
      {
        option_id: "allow",
        label: "Allow",
        intent: { action: "allow", scope: "once" },
      },
      {
        option_id: "deny",
        label: "Deny",
        intent: { action: "reject", scope: "once" },
      },
    ],
  }
}

const ids = (t: ClientTranscript) => t.items.map((item) => item.id)
const turnIds = (t: ClientTranscript) => t.turns.map((turn) => turn.turn_id)

function itemOf(t: ClientTranscript, id: string): Item {
  const pos = t.index.get(id)
  if (pos === undefined) throw new Error(`no item ${id}`)
  return t.items[pos]
}

function textOf(t: ClientTranscript, id: string): string {
  const item = itemOf(t, id)
  if (!("text" in item) || typeof item.text !== "string") {
    throw new Error(`${id} has no text`)
  }
  return item.text
}

function toolOf(t: ClientTranscript, id: string) {
  const item = itemOf(t, id)
  if (item.type !== "tool_call") throw new Error(`${id} is no tool call`)
  return item
}

/** The parts of `t` the reducer defines, for equality across runs. */
function state(t: ClientTranscript) {
  return {
    turns: t.turns,
    items: t.items,
    resync: [...t.resync].sort(),
    trimmed: [...t.trimmed].sort(),
    openRequests: t.openRequests,
    session: t.session,
    older: t.older,
  }
}

/** Three turns of a user message and replies. */
function threeTurns(): AgentEvent[] {
  return [
    started("t1"),
    upsert(user("u1", "t1")),
    upsert(text("a1", "t1", "completed", "one")),
    completed("t1"),
    started("t2"),
    upsert(user("u2", "t2")),
    upsert(text("a2", "t2", "completed", "two")),
    upsert(text("b2", "t2", "completed", "two more")),
    completed("t2"),
    started("t3"),
    upsert(user("u3", "t3")),
    upsert(text("a3", "t3", "completed", "three")),
    completed("t3"),
  ]
}

// ---- snapshots and pages ---------------------------------------------------

describe("transcriptFromSnapshot", () => {
  it("reads the tail fixture whole", () => {
    const snapshot = snapshotFixture()
    const t = transcriptFromSnapshot(snapshot, "conn-1")
    expect(t.connectionId).toBe("conn-1")
    expect(t.seq).toBe(412)
    expect(turnIds(t)).toEqual(["turn-118", "turn-119"])
    expect(ids(t)).toEqual([
      "seg0:msg:0",
      "seg0:tool:toolu_01",
      "seg0:msg:1",
      "seg0:tool:toolu_02",
      "seg0:task:bash_1",
    ])
    expect(t.index.get("seg0:msg:1")).toBe(2)
    expect([...t.trimmed]).toEqual(["seg0:tool:toolu_01"])
    expect(t.resync.size).toBe(0)
    expect(t.openRequests.map((r) => r.request_id)).toEqual(["ctrl:req_7"])
    expect(t.session.title).toBe("Fix flaky test")
    expect(t.older).toEqual({ before: 118, prefix_hash: "9f3c2a71d04be655" })
    // The untagged background task counts with the turn before it.
    expect(t.membership.get("seg0:task:bash_1")).toBe("turn-119")
  })

  it("groups by the turn an item names, inferring only for untagged ones", () => {
    const t = transcriptFromSnapshot(
      {
        seq: 1,
        turns: [{ turn_id: "t2", attempt: 1 }],
        items: [
          // Names a turn before the window.
          text("old", "t1", "completed", "x"),
          text("untagged", null, "completed", "y"),
          text("new", "t2", "completed", "z"),
        ],
        session: {},
      },
      null
    )
    expect(t.membership.get("old")).toBe("t1")
    expect(t.membership.get("untagged")).toBe("t1")
    expect(t.membership.get("new")).toBe("t2")
    expect(turnOfItem(t, t.items[0])).toBe("t1")
    expect(turnOfItem(t, t.items[2])).toBe("t2")
  })

  it("reads a history transcript with no connection and no window", () => {
    const t = transcriptFromSnapshot({ seq: 3, session: {} }, null)
    expect(t.connectionId).toBeNull()
    expect(t.items).toEqual([])
    expect(t.turns).toEqual([])
    expect(t.older).toBeNull()
  })
})

describe("prependPage", () => {
  it("puts the older page in front and takes its cursor", () => {
    const t = prependPage(
      transcriptFromSnapshot(snapshotFixture(), "conn-1"),
      pageFixture()
    )
    expect(turnIds(t)).toEqual(["turn-116", "turn-117", "turn-118", "turn-119"])
    expect(ids(t).slice(0, 4)).toEqual([
      "seg0:codex:thr:turn-116:m:0",
      "seg0:codex:thr:turn-116:i:rs_1",
      "seg0:codex:thr:turn-117:i:task_9",
      "seg0:msg:0",
    ])
    expect(t.index.get("seg0:msg:0")).toBe(3)
    expect(t.older).toEqual({
      before: 116,
      prefix_hash: "04d1c9e8a7f3b260",
      user_messages: 114,
    })
    expect(t.membership.get("seg0:codex:thr:turn-117:i:task_9")).toBe(
      "turn-117"
    )
  })

  it("adds nothing twice, and is the same transcript when it adds nothing", () => {
    const base = transcriptFromSnapshot(snapshotFixture(), "conn-1")
    const once = prependPage(base, pageFixture())
    const twice = prependPage(once, { ...pageFixture(), older: once.older! })
    expect(twice).toBe(once)
    expect(ids(twice)).toEqual(ids(once))
  })
})

describe("mergeChanges", () => {
  const base = () =>
    transcriptFromSnapshot(snapshotFixture("since_base"), "conn-1")
  const answer = () => snapshotFixture("since_answer")

  it("puts the shared answer in as the Rust side does", () => {
    const t = base()
    const merged = mergeChanges(t, answer())!
    expect(merged).toEqual(
      transcriptFromSnapshot(snapshotFixture("since_result"), "conn-1")
    )
    // What didn't change is drawn already.
    const same = ["seg0:msg:0", "seg0:tool:toolu_01", "seg0:task:bash_1"]
    for (const id of same) {
      expect(merged.items[merged.index.get(id)!], id).toBe(
        t.items[t.index.get(id)!]
      )
    }
    expect(merged.turns[0]).toBe(t.turns[0])
    expect(merged.loaded).toBe(t.loaded)
    expect(t).toEqual(base())
  })

  it("goes on with an item that was open", () => {
    const merged = mergeChanges(base(), answer())!
    const event: AgentEvent = {
      type: "item.append_text",
      item_id: "live:text:2",
      channel: "text",
      from: 4,
      text: "itted.",
    }
    const next = applyAgentEvent(merged, event, 62, NOW)
    expect(next.items[next.items.length - 1]).toMatchObject({
      text: "Committed.",
    })
  })

  it("judges a cut call again only when it changed", () => {
    const t = base()
    const quiet = { ...answer(), items: [], turns: [], trimmed: [] }
    const place = { items: 7, turns: 2 }
    const kept = mergeChanges(t, { ...quiet, changes: place })!
    expect([...kept.trimmed]).toEqual(["seg0:tool:toolu_01"])

    const whole = { ...t.items[1], output: "log" } as Item
    const changes = { ...place, at: [1] }
    const read = mergeChanges(t, { ...quiet, items: [whole], changes })!
    expect(read.trimmed.size).toBe(0)
    const cut = { ...quiet, items: [t.items[3]], trimmed: [t.items[3].id] }
    const more = mergeChanges(t, { ...cut, changes: { ...place, at: [3] } })!
    expect([...more.trimmed]).toEqual([t.items[1].id, t.items[3].id])
  })

  it("is nothing where the two don't fit", () => {
    const t = base()
    const fits = answer()
    const changes = fits.changes!
    const older = fits.older!
    const others: TranscriptSnapshot[] = [
      // Not an answer to `since` at all.
      snapshotFixture("since_result"),
      // Other counts: something is missing here, or too much.
      { ...fits, changes: { ...changes, items: changes.items + 1 } },
      { ...fits, changes: { ...changes, turns: changes.turns + 1 } },
      { ...fits, changes: { ...changes, removed: ["live:text:1"] } },
      // Places that aren't in the window, or not one for each item.
      { ...fits, changes: { ...changes, at: [3, 4, 6, 8] } },
      { ...fits, changes: { ...changes, at: [3, 4, 6] } },
      // Another window.
      { ...fits, older: { ...older, prefix_hash: "0" } },
      { ...fits, older: undefined },
    ]
    expect(others.map((other) => mergeChanges(t, other))).toEqual(
      others.map(() => null)
    )
    expect(mergeChanges(t, fits)).not.toBeNull()
  })
})

describe("replaceItem", () => {
  it("brings a trimmed item back whole", () => {
    const t = transcriptFromSnapshot(snapshotFixture(), "conn-1")
    const whole: Item = {
      ...itemOf(t, "seg0:tool:toolu_01"),
      output: "x".repeat(10),
    } as Item
    const next = replaceItem(t, whole)
    expect(itemOf(next, "seg0:tool:toolu_01")).toBe(whole)
    expect(next.trimmed.has("seg0:tool:toolu_01")).toBe(false)
    // Untouched items keep their objects.
    expect(next.items[0]).toBe(t.items[0])
  })

  it("is the same transcript for an item it does not hold", () => {
    const t = empty()
    expect(replaceItem(t, text("ghost", null, "completed", ""))).toBe(t)
  })
})

// ---- items -----------------------------------------------------------------

describe("item.upsert", () => {
  it("appends new items in order and replaces known ones in place", () => {
    const t = run([
      upsert(text("a", null, "in_progress", "one")),
      upsert(text("b", null, "in_progress", "two")),
      upsert(text("a", null, "completed", "one, done")),
    ])
    expect(ids(t)).toEqual(["a", "b"])
    expect(textOf(t, "a")).toBe("one, done")
    expect(itemOf(t, "a").status).toBe("completed")
  })

  it("applies the event fixture", () => {
    const t = run([eventFixture("event.item_upsert")])
    expect(ids(t)).toEqual(["seg0:msg:1"])
    expect(textOf(t, "seg0:msg:1")).toBe("Looking at the failing test")
  })

  it("is the same transcript for a repeated upsert (no seq, no copy)", () => {
    const t = run([upsert(text("a", null, "completed", "same"))])
    const again = applyAgentEvent(
      t,
      upsert(text("a", null, "completed", "same")),
      t.seq + 1,
      NOW
    )
    expect(again).toBe(t)
  })
})

describe("item.append_text", () => {
  it("appends at the UTF-8 byte offset (CJK, emoji, accents)", () => {
    const t = run([
      upsert(text("a", null, "in_progress", "")),
      delta("a", "text", 0, "héllo"),
      // "héllo" is 6 bytes.
      delta("a", "text", 6, " wörld"),
      upsert({ id: "r", status: "in_progress", type: "reasoning", text: "Hm" }),
      delta("r", "text", 2, "m."),
      upsert({ id: "p", status: "in_progress", type: "plan", text: "" }),
      delta("p", "text", 0, "1. Fix"),
      upsert(text("cjk", null, "in_progress", "")),
      delta("cjk", "text", 0, "你好"),
      // Two CJK characters are 6 bytes.
      delta("cjk", "text", 6, "，世界"),
      upsert(text("emoji", null, "in_progress", "")),
      delta("emoji", "text", 0, "ok 👍"),
      // "ok " is 3 bytes and the emoji 4 (two UTF-16 units).
      delta("emoji", "text", 7, " 🎉"),
      upsert(toolCall("c")),
      delta("c", "input", 0, '{"cmd"'),
      delta("c", "input", 6, ":1}"),
    ])
    expect(textOf(t, "a")).toBe("héllo wörld")
    expect(textOf(t, "r")).toBe("Hmm.")
    expect(textOf(t, "p")).toBe("1. Fix")
    expect(textOf(t, "cjk")).toBe("你好，世界")
    expect(textOf(t, "emoji")).toBe("ok 👍 🎉")
    expect(toolOf(t, "c").input_streaming).toBe('{"cmd":1}')
    expect(t.resync.size).toBe(0)
  })

  it("applies the event fixture at its byte offset", () => {
    const t = run([
      eventFixture("event.item_upsert"),
      eventFixture("event.item_append_text"),
    ])
    expect(textOf(t, "seg0:msg:1")).toBe("Looking at the failing test now.")
  })

  it("drops a delta at the wrong offset until the next upsert", () => {
    let t = run([
      upsert(text("a", null, "in_progress", "abc")),
      // A missed delta: the copy is 3 bytes, the delta says 2.
      delta("a", "text", 2, "x"),
      // Its offset matches the copy, but the item is out of step: dropped.
      delta("a", "text", 3, "d"),
      // A repeated one.
      delta("a", "text", 0, "abc"),
    ])
    expect(textOf(t, "a")).toBe("abc")
    expect(t.resync.has("a")).toBe(true)

    t = run([upsert(text("a", null, "in_progress", "abcdef"))], t)
    expect(textOf(t, "a")).toBe("abcdef")
    expect(t.resync.has("a")).toBe(false)

    // Back in step: a matching delta appends again.
    t = run([delta("a", "text", 6, "g")], t)
    expect(textOf(t, "a")).toBe("abcdefg")
  })

  it("counts a multi-byte offset wrong by one unit as out of step", () => {
    // "你" is 3 bytes but one UTF-16 unit: a `from` of 1 is a client that
    // counted characters, not bytes.
    const t = run([
      upsert(text("a", null, "in_progress", "你")),
      delta("a", "text", 1, "好"),
    ])
    expect(textOf(t, "a")).toBe("你")
    expect(t.resync.has("a")).toBe(true)
  })

  it("ignores a delta for an item it does not hold", () => {
    const t = run([upsert(text("a", null, "in_progress", "x"))])
    expect(applyAgentEvent(t, delta("ghost", "text", 0, "y"), 9, NOW)).toBe(t)
  })
})

describe("item.append_output", () => {
  it("appends or replaces output on tool calls only", () => {
    const t = run([
      upsert(toolCall("c")),
      output("c", "one "),
      output("c", "two"),
      upsert(text("a", null, "in_progress", "words")),
      output("a", "ignored"),
    ])
    expect(toolOf(t, "c").output).toBe("one two")
    expect(textOf(t, "a")).toBe("words")
    const replaced = run([output("c", "fresh", true)], t)
    expect(toolOf(replaced, "c").output).toBe("fresh")
  })
})

describe("item.close", () => {
  it("sets the status, and ignores what it does not hold", () => {
    const t = run([
      upsert(text("a", null, "in_progress", "x")),
      close("a", "failed"),
      close("ghost", "completed"),
    ])
    expect(ids(t)).toEqual(["a"])
    expect(itemOf(t, "a").status).toBe("failed")
  })
})

describe("retraction", () => {
  it("removes the item and its dependents recursively", () => {
    let t = run([
      upsert(text("keep", null, "completed", "kept")),
      // `call` started subagent `sub` (linked only by `subagent_ref`).
      upsert(toolCall("call", null, "sub")),
      upsert(subagent("sub")),
      // Inside the subagent: a tool call, text under that call, and a
      // background task it started.
      upsert(toolCall("inner", "sub")),
      upsert(nestedText("words", "inner", "deep")),
      upsert(backgroundTask("bg", null, "inner")),
      upsert(text("after", null, "completed", "also kept")),
      close("call", "retracted"),
    ])
    expect(ids(t)).toEqual(["keep", "after"])

    // Positions were rebuilt: later events find the right items.
    t = run(
      [
        delta("after", "text", 9, "!"),
        upsert(text("new", null, "completed", "new")),
      ],
      t
    )
    expect(textOf(t, "after")).toBe("also kept!")
    expect(ids(t)).toEqual(["keep", "after", "new"])
    expect(t.index.get("new")).toBe(2)

    // Retracting what isn't there changes nothing.
    expect(applyAgentEvent(t, close("call", "retracted"), 99, NOW)).toBe(t)
  })

  it("removes the dependents of an item never seen", () => {
    const t = run([
      upsert(nestedText("child", "ghost", "under a call never seen")),
      upsert(toolCall("grandchild", "child")),
      upsert(text("other", null, "completed", "stays")),
      close("ghost", "retracted"),
    ])
    expect(ids(t)).toEqual(["other"])
  })

  it("retracts on an upsert carrying `retracted`", () => {
    const t = run([
      upsert(text("a", null, "in_progress", "partial")),
      upsert(text("a", null, "retracted", "")),
    ])
    expect(ids(t)).toEqual([])
  })
})

describe("item.rebind", () => {
  it("moves the id and every reference to it", () => {
    const t = run([
      upsert(toolCall("p", null, "sub-p")),
      upsert(nestedText("under", "p", "nested")),
      upsert(backgroundTask("bg", null, "p")),
      upsert(toolCall("pointer", null, "p")),
      open(approval("r1", "p", "Run?")),
      rebind("p", "d"),
    ])
    expect(ids(t)).toEqual(["d", "under", "bg", "pointer"])
    expect(t.index.has("p")).toBe(false)
    expect(t.index.get("d")).toBe(0)
    expect(itemOf(t, "under").parent_id).toBe("d")
    const task = itemOf(t, "bg")
    expect(task.type === "background_task" && task.tool_call).toBe("d")
    expect(toolOf(t, "pointer").subagent_ref).toBe("d")
    expect(t.openRequests[0].item_id).toBe("d")
    expect(toolOf(t, "d").approval?.request_id).toBe("r1")
  })

  it("applies the event fixture", () => {
    const t = run([
      upsert(text("provisional:7", null, "in_progress", "x")),
      eventFixture("event.item_rebind"),
    ])
    expect(ids(t)).toEqual(["seg0:entry:a1b2:0"])
  })

  it("changes nothing for an unknown id or onto itself", () => {
    const t = run([upsert(text("a", null, "completed", "x"))])
    expect(applyAgentEvent(t, rebind("ghost", "b"), 9, NOW)).toBe(t)
    expect(applyAgentEvent(t, rebind("a", "a"), 9, NOW)).toBe(t)
  })

  it("onto a present id keeps the later content at the earlier place", () => {
    // The provisional item came first; the durable id was upserted after it
    // with the newer content.
    let t = run([
      upsert(text("p", null, "in_progress", "partial")),
      upsert(text("x", null, "completed", "between")),
      upsert(text("d", null, "completed", "full reply")),
      rebind("p", "d"),
    ])
    expect(ids(t)).toEqual(["d", "x"])
    expect(textOf(t, "d")).toBe("full reply")
    expect(itemOf(t, "d").status).toBe("completed")
    expect(t.index.get("x")).toBe(1)

    // The provisional item changed last: its content wins.
    t = run([
      upsert(text("d", null, "in_progress", "stale")),
      upsert(text("p", null, "in_progress", "")),
      delta("p", "text", 0, "fresh"),
      rebind("p", "d"),
    ])
    expect(ids(t)).toEqual(["d"])
    expect(textOf(t, "d")).toBe("fresh")
  })

  // Rust: a_rebind_merge_keeps_the_newer_content_and_the_approval_whose_
  // request_resolves_it.
  it("merging keeps the newer content and the approval its request resolves", () => {
    const durable: Item = {
      id: "d",
      status: "in_progress",
      type: "tool_call",
      name: "Bash",
      canonical: "shell",
      input: { command: "npm test" },
    }
    const optionOf = (x: ClientTranscript) => toolOf(x, "d").approval?.option_id

    // Answered after the rebind: the request moved to `d` and still owns the
    // approval carried onto it.
    let t = run([
      upsert(toolCall("p")),
      open(approval("r", "p", "Run?")),
      upsert(durable),
      rebind("p", "d"),
    ])
    expect(ids(t)).toEqual(["d"])
    expect(toolOf(t, "d").input).toEqual({ command: "npm test" })
    expect(toolOf(t, "d").approval).toEqual({ request_id: "r" })
    expect(t.openRequests[0].item_id).toBe("d")
    t = run([resolvedWith("r", "allow")], t)
    expect(optionOf(t)).toBe("allow")

    // Answered before the rebind: the answer is no content change, so `d`'s
    // input still wins, and the answered approval comes along.
    t = run([
      upsert(toolCall("p")),
      open(approval("r", "p", "Run?")),
      upsert(durable),
      resolvedWith("r", "allow"),
      rebind("p", "d"),
    ])
    expect(ids(t)).toEqual(["d"])
    expect(toolOf(t, "d").input).toEqual({ command: "npm test" })
    expect(optionOf(t)).toBe("allow")

    // Each side asked: the newest request's approval survives, and a late
    // answer to the older one leaves it alone.
    t = run([
      upsert(toolCall("p")),
      open(approval("r1", "p", "Run?")),
      upsert(durable),
      open(approval("r2", "d", "Run?")),
      rebind("p", "d"),
      resolvedWith("r1", "allow"),
    ])
    expect(toolOf(t, "d").approval).toEqual({ request_id: "r2" })
    t = run([resolvedWith("r2", "deny")], t)
    expect(optionOf(t)).toBe("deny")
  })

  it("merging after a hydrate keeps the approval the snapshot carried", () => {
    const durable: Item = {
      id: "d",
      status: "in_progress",
      type: "tool_call",
      name: "Bash",
      canonical: "shell",
      input: { command: "npm test" },
    }
    // The snapshot has the provisional call with its open approval.
    let t = transcriptFromSnapshot(
      {
        seq: 5,
        items: [{ ...toolCall("p"), approval: { request_id: "r" } } as Item],
        open_requests: [approval("r", "p", "Run?")],
        session: {},
      },
      "conn-1"
    )
    t = run([upsert(durable), rebind("p", "d")], t)
    expect(ids(t)).toEqual(["d"])
    expect(toolOf(t, "d").input).toEqual({ command: "npm test" })
    expect(toolOf(t, "d").approval).toEqual({ request_id: "r" })
    t = run([resolvedWith("r", "allow")], t)
    expect(toolOf(t, "d").approval?.option_id).toBe("allow")

    // A settled approval from the snapshot (its request no longer open)
    // comes along too.
    const settled = { request_id: "r0", option_id: "allow", label: "Allow" }
    t = transcriptFromSnapshot(
      {
        seq: 5,
        items: [{ ...toolCall("p"), approval: settled } as Item],
        session: {},
      },
      "conn-1"
    )
    t = run([upsert(durable), rebind("p", "d")], t)
    expect(toolOf(t, "d").approval).toEqual(settled)
  })

  it("merging onto a call an older page brought keeps its approval", () => {
    const settled = { request_id: "r0", option_id: "deny", label: "Deny" }
    let t = transcriptFromSnapshot(
      {
        seq: 5,
        turns: [{ turn_id: "t2", attempt: 1 }],
        items: [{ ...toolCall("d"), turn_id: "t2" } as Item],
        older: { before: 1, prefix_hash: "h" },
        session: {},
      },
      "conn-1"
    )
    t = prependPage(t, {
      seq: 5,
      turns: [{ turn_id: "t1", attempt: 1 }],
      items: [{ ...toolCall("p"), turn_id: "t1", approval: settled } as Item],
    })
    // The durable call changed since: its content wins, the approval stays.
    t = run(
      [
        upsert({
          ...toolCall("d"),
          turn_id: "t2",
          status: "completed",
        } as Item),
        rebind("p", "d"),
      ],
      t
    )
    expect(itemOf(t, "d").status).toBe("completed")
    expect(toolOf(t, "d").approval).toEqual(settled)
  })
})

// ---- turns -----------------------------------------------------------------

describe("turns", () => {
  it("closes a finished turn's open items, but not work that outlives it", () => {
    const t = run([
      started("t1"),
      upsert(text("a", "t1", "in_progress", "x")),
      upsert(backgroundTask("bg", null, null)),
      upsert(subagent("sub")),
      completed("t1"),
    ])
    expect(itemOf(t, "a").status).toBe("completed")
    expect(itemOf(t, "bg").status).toBe("in_progress")
    expect(itemOf(t, "sub").status).toBe("in_progress")
    expect(t.turns[0].stop_reason).toBe("end_turn")
  })

  it("cancels the open items of a cancelled or superseded turn", () => {
    for (const reason of ["cancelled", "superseded"] as const) {
      const t = run([
        started("t1"),
        upsert(toolCall("c")),
        completed("t1", reason),
      ])
      expect(itemOf(t, "c").status).toBe("cancelled")
    }
  })

  it("lets a new attempt reopen a turn", () => {
    const t = run([started("t1"), completed("t1", "error"), started("t1", 2)])
    expect(t.turns).toEqual([{ turn_id: "t1", attempt: 2 }])
  })

  it("records the completion of a turn it never saw start", () => {
    const t = run([completed("t9")])
    expect(turnIds(t)).toEqual(["t9"])
  })

  it("gives the first turn the untagged items before it", () => {
    const t = run([
      upsert(notice("hello")),
      started("t1"),
      upsert(text("a", null, "completed", "x")),
    ])
    expect(t.membership.get("hello")).toBe("t1")
    expect(t.membership.get("a")).toBe("t1")
  })
})

describe("thread.reset", () => {
  it("drops items and turns but keeps requests and the session", () => {
    let t = run([
      ...threeTurns(),
      open(approval("r1", null, "Still open?")),
      { type: "session.patch", patch: { title: "Kept" } },
      { type: "thread.reset" },
    ])
    expect(ids(t)).toEqual([])
    expect(turnIds(t)).toEqual([])
    expect(t.openRequests).toHaveLength(1)
    expect(t.session.title).toBe("Kept")
    expect(t.older).toBeNull()

    // The old ids are free again.
    t = run([upsert(user("u1", null))], t)
    expect(ids(t)).toEqual(["u1"])
  })
})

describe("thread.truncate", () => {
  it("mid-turn drops the item, everything after it, and later turns", () => {
    const t = run([...threeTurns(), truncate("a2")])
    expect(ids(t)).toEqual(["u1", "a1", "u2"])
    expect(turnIds(t)).toEqual(["t1", "t2"])
  })

  it("at a turn's first item drops that turn too", () => {
    let t = run([...threeTurns(), truncate("u2")])
    expect(ids(t)).toEqual(["u1", "a1"])
    expect(turnIds(t)).toEqual(["t1"])

    // Before the first turn: nothing is left.
    t = run([upsert(notice("hello")), ...threeTurns(), truncate("hello")])
    expect(ids(t)).toEqual([])
    expect(turnIds(t)).toEqual([])
  })

  it("keeps the turns whose items survive", () => {
    // `late` belongs to t1 but arrives after t2's message.
    const interleaved: AgentEvent[] = [
      started("t1"),
      upsert(user("u1", "t1")),
      completed("t1"),
      started("t2"),
      upsert(user("u2", "t2")),
      upsert(text("late", "t1", "completed", "late reply")),
      completed("t2"),
    ]
    let t = run([...interleaved, truncate("late")])
    expect(ids(t)).toEqual(["u1", "u2"])
    expect(turnIds(t)).toEqual(["t1", "t2"])

    t = run([...interleaved, truncate("u2")])
    expect(ids(t)).toEqual(["u1"])
    expect(turnIds(t)).toEqual(["t1"])
  })

  it("changes nothing at an unknown item", () => {
    const t = run(threeTurns())
    expect(applyAgentEvent(t, truncate("missing"), 99, NOW)).toBe(t)
  })

  it("applies the event fixture", () => {
    const t = run([
      upsert(text("seg0:msg:4", null, "completed", "a")),
      upsert(text("seg0:msg:5", null, "completed", "b")),
      upsert(text("seg0:msg:6", null, "completed", "c")),
      eventFixture("event.thread_truncate"),
    ])
    expect(ids(t)).toEqual(["seg0:msg:4"])
  })
})

// ---- requests --------------------------------------------------------------

describe("requests", () => {
  it("open, resolve and withdraw in order", () => {
    let t = run([
      open(approval("r1", null, "One?")),
      open(approval("r2", null, "Two?")),
      open(approval("r3", null, "Three?")),
      // Opened again: replaced where it stands.
      open(approval("r2", null, "Two, reworded?")),
    ])
    const openIds = (x: ClientTranscript) =>
      x.openRequests.map((request) => request.request_id)
    expect(openIds(t)).toEqual(["r1", "r2", "r3"])
    const second = t.openRequests[1]
    expect(second.type === "approval" && second.title).toBe("Two, reworded?")

    t = run([resolvedWith("r2", "allow"), withdrawn("r1")], t)
    expect(openIds(t)).toEqual(["r3"])
    // Settling what is not open changes nothing.
    expect(applyAgentEvent(t, withdrawn("r1"), 99, NOW)).toBe(t)
  })

  it("projects a tool approval onto its call; the latest request owns it", () => {
    let t = run([
      upsert(toolCall("c")),
      open(approval("r1", "c", "Run?")),
      open(approval("r2", "c", "Run again?")),
    ])
    expect(toolOf(t, "c").approval).toEqual({ request_id: "r2" })

    // A late answer to the older request leaves the newer one alone.
    t = run([resolvedWith("r1", "allow")], t)
    expect(toolOf(t, "c").approval).toEqual({ request_id: "r2" })

    t = run([resolvedWith("r2", "allow")], t)
    expect(toolOf(t, "c").approval).toEqual({
      request_id: "r2",
      option_id: "allow",
      label: "Allow",
      intent: { action: "allow", scope: "once" },
      origin: { type: "user" },
      at: NOW,
    })
  })

  it("records no option for a withdrawn approval", () => {
    const t = run([
      upsert(toolCall("c")),
      open(approval("r1", "c", "Run?")),
      withdrawn("r1"),
    ])
    expect(toolOf(t, "c").approval).toEqual({ request_id: "r1", at: NOW })
  })

  it("keeps the projected approval through an upsert that carries none", () => {
    let t = run([upsert(toolCall("c")), open(approval("r1", "c", "Run?"))])
    t = run([upsert({ ...toolCall("c"), status: "completed" } as Item)], t)
    expect(toolOf(t, "c").approval).toEqual({ request_id: "r1" })
    expect(itemOf(t, "c").status).toBe("completed")
  })

  it("projects a request opened before its call onto the call", () => {
    const t = run([open(approval("r1", "c", "Run?")), upsert(toolCall("c"))])
    expect(toolOf(t, "c").approval).toEqual({ request_id: "r1" })
  })

  it("applies the open and resolved fixtures", () => {
    const t = run([
      upsert({ ...toolCall("seg0:tool:call_9"), turn_id: "turn-1" } as Item),
      eventFixture("event.request_open"),
      eventFixture("event.request_resolved"),
    ])
    expect(t.openRequests).toEqual([])
    expect(toolOf(t, "seg0:tool:call_9").approval).toEqual({
      request_id: "jsonrpc:41/approval:2",
      option_id: "accept",
      label: "Yes",
      intent: { action: "allow", scope: "once" },
      origin: { type: "cli_policy", run_id: "run-77" },
      at: NOW,
    })
  })
})

// ---- session ---------------------------------------------------------------

describe("session.patch", () => {
  it("sets, keeps and clears fields", () => {
    let t = run([
      {
        type: "session.patch",
        patch: { title: "One", prompt_suggestion: "next", config_stale: true },
      },
    ])
    expect(t.session).toEqual({
      title: "One",
      prompt_suggestion: "next",
      config_stale: true,
    })
    t = run(
      [
        {
          type: "session.patch",
          patch: { prompt_suggestion: null, config_stale: false },
        },
      ],
      t
    )
    expect(t.session).toEqual({ title: "One" })
  })

  it("is the same transcript for a patch that changes nothing", () => {
    const t = run([{ type: "session.patch", patch: { title: "Same" } }])
    expect(
      applyAgentEvent(
        t,
        { type: "session.patch", patch: { title: "Same" } },
        99,
        NOW
      )
    ).toBe(t)
  })
})

describe("unknown events", () => {
  it("are ignored", () => {
    const t = run([upsert(text("a", null, "completed", "x"))])
    expect(applyAgentEvent(t, { type: "unknown" }, 9, NOW)).toBe(t)
    expect(applyAgentEvent(t, eventFixture("event.unknown"), 9, NOW)).toBe(t)
  })
})

// ---- seq, replay, structural sharing ---------------------------------------

describe("seq", () => {
  it("advances to the seq of the last event that changed something", () => {
    const t = applyAgentEvents(
      empty(),
      [
        { seq: 1, event: upsert(text("a", null, "in_progress", "x")) },
        { seq: 2, event: delta("a", "text", 1, "y") },
        { seq: 3, event: { type: "unknown" } },
      ],
      NOW
    )
    expect(t.seq).toBe(2)
  })
})

describe("replay", () => {
  const stream: AgentEvent[] = [
    upsert(notice("hello")),
    ...threeTurns(),
    started("t4"),
    upsert(user("u4", "t4")),
    upsert(text("a4", "t4", "in_progress", "")),
    delta("a4", "text", 0, "你好 "),
    delta("a4", "text", 7, "👋"),
    upsert(toolCall("c4")),
    open(approval("r4", "c4", "Run?")),
    output("c4", "out"),
    resolvedWith("r4", "deny"),
    rebind("c4", "c4-final"),
    { type: "session.patch", patch: { title: "Replayed" } },
    truncate("a3"),
  ]

  it("from scratch gives the same state", () => {
    expect(state(run(stream))).toEqual(state(run(stream)))
  })

  it("gives the same state batched as one by one", () => {
    let seq = 0
    const batched = applyAgentEvents(
      empty(),
      stream.map((event) => ({ seq: ++seq, event })),
      NOW
    )
    expect(state(batched)).toEqual(state(run(stream)))
    expect(batched.seq).toBe(run(stream).seq)
  })

  it("is the same transcript when the applied tail is delivered again", () => {
    const t = run(stream)
    // The truncate dropped t4; what is left delivered again.
    const tail: AgentEvent[] = [
      upsert(itemOf(t, "u2")),
      upsert(itemOf(t, "u3")),
      close("a1", "completed"),
      completed("t2"),
      rebind("c4", "c4-final"),
      resolvedWith("r4", "deny"),
      withdrawn("r4"),
      { type: "session.patch", patch: { title: "Replayed" } },
      truncate("a3"),
    ]
    const again = applyAgentEvents(
      t,
      tail.map((event, i) => ({ seq: t.seq + 1 + i, event })),
      NOW
    )
    expect(again).toBe(t)
  })

  it("is idempotent for duplicated upserts and closes", () => {
    const t = run(stream)
    const again = run(
      [
        upsert(itemOf(t, "u1")),
        close("a1", "completed"),
        upsert(itemOf(t, "b2")),
      ],
      t
    )
    expect(again).toBe(t)
  })
})

describe("an ACP conversation", () => {
  // What the backend's mirror publishes for a connection no driver hosts
  // (`codeg-acp/src/acp/mirror.rs`): the same events a driver's would be.
  const PLAN: AgentRequest = {
    request_id: "ap-1",
    turn_id: "acp:4",
    response_route: "live",
    type: "approval",
    subject: "plan",
    title: "",
    detail: "# Plan\n\n1. Fix the test",
    options: [
      {
        option_id: "approve",
        label: "",
        intent: { action: "allow", scope: "once" },
      },
    ],
  }
  const call = (status: ItemStatus, printed?: string): Item =>
    ({
      ...toolCall("s:tool:c1"),
      turn_id: "acp:4",
      status,
      ...(printed ? { output: printed } : {}),
    }) as Item

  it("shows the running turn with what it waits for", () => {
    const t = run([
      { type: "session.patch", patch: {} },
      started("acp:4"),
      upsert(user("s:user:m1", "acp:4")),
      upsert(text("s:text:1", "acp:4", "in_progress", "Look")),
      delta("s:text:1", "text", 4, "ing"),
      close("s:text:1", "completed"),
      upsert(call("in_progress")),
      open(approval("req-1", "s:tool:c1", "npm test")),
    ])
    expect(ids(t)).toEqual(["s:user:m1", "s:text:1", "s:tool:c1"])
    expect(textOf(t, "s:text:1")).toBe("Looking")
    expect(runningTurnOf(t)?.turn_id).toBe("acp:4")
    expect(t.openRequests.map((request) => request.request_id)).toEqual([
      "req-1",
    ])
    expect(toolOf(t, "s:tool:c1").approval).toEqual({ request_id: "req-1" })
  })

  it("ends with the answers it was given and nothing left open", () => {
    const t = run([
      started("acp:4"),
      upsert(user("s:user:m1", "acp:4")),
      upsert(call("in_progress")),
      open(approval("req-1", "s:tool:c1", "npm test")),
      resolvedWith("req-1", "allow"),
      upsert(call("completed", "1 passed")),
      open(PLAN),
      // Approved: the card's one option, whose words are the card's own.
      resolvedWith("ap-1", "approve"),
      completed("acp:4"),
    ])
    expect(t.openRequests).toEqual([])
    expect(runningTurnOf(t)).toBeNull()
    expect(toolOf(t, "s:tool:c1")).toMatchObject({
      status: "completed",
      output: "1 passed",
      approval: { option_id: "allow", label: "Allow" },
    })
  })
})

describe("structural sharing", () => {
  it("copies only what a delta changes", () => {
    const t = run([
      started("t1"),
      upsert(user("u1", "t1")),
      upsert(text("a", "t1", "in_progress", "x")),
    ])
    const next = applyAgentEvent(t, delta("a", "text", 1, "y"), t.seq + 1, NOW)
    expect(next).not.toBe(t)
    expect(next.items).not.toBe(t.items)
    expect(next.items[0]).toBe(t.items[0])
    expect(next.turns).toBe(t.turns)
    expect(next.index).toBe(t.index)
    expect(next.openRequests).toBe(t.openRequests)
    expect(next.session).toBe(t.session)
    expect(next.membership).toBe(t.membership)
  })

  it("never mutates the transcript it was given", () => {
    const t = run([upsert(text("a", null, "in_progress", "x"))])
    const items = t.items
    const first = t.items[0]
    run(
      [delta("a", "text", 1, "y"), upsert(text("b", null, "completed", ""))],
      t
    )
    expect(t.items).toBe(items)
    expect(t.items).toHaveLength(1)
    expect(t.items[0]).toBe(first)
    expect(textOf(t, "a")).toBe("x")
  })
})

// ---- the remaining contract fixtures ----------------------------------------

describe("contract fixtures", () => {
  it("event.item_append_output replaces the output", () => {
    const t = run([
      upsert({ ...toolCall("seg0:tool:toolu_01"), output: "stale" } as Item),
      eventFixture("event.item_append_output"),
    ])
    expect(toolOf(t, "seg0:tool:toolu_01").output).toBe("running 12 tests\n")
  })

  it("event.item_close retracts the item", () => {
    const t = run([
      upsert(text("seg0:msg:1", null, "completed", "kept")),
      upsert(text("seg0:msg:2", null, "in_progress", "gone")),
      eventFixture("event.item_close"),
    ])
    expect(ids(t)).toEqual(["seg0:msg:1"])
  })

  it("event.session_patch sets the session fields, leaving cleared ones out", () => {
    const t = run([
      { type: "session.patch", patch: { retry: { attempt: 1 } } },
      eventFixture("event.session_patch"),
    ])
    expect(t.session.title).toBe("Fix flaky test")
    expect(t.session.context_usage).toEqual({ used: 51200, size: 200000 })
    expect(t.session.config_stale).toBe(true)
    expect(t.session.prompt_suggestion).toBe("run the tests again")
    expect("retry" in t.session).toBe(false)
  })

  it("event.thread_reset empties the thread", () => {
    const t = run([...threeTurns(), eventFixture("event.thread_reset")])
    expect(ids(t)).toEqual([])
    expect(turnIds(t)).toEqual([])
  })

  it("event.turn_started adds the turn with its origin", () => {
    const t = run([eventFixture("event.turn_started")])
    expect(t.turns).toEqual([
      { turn_id: "turn-2", attempt: 1, origin: "agent" },
    ])
  })

  it("event.turn_completed records the failure and closes the turn", () => {
    const t = run([
      started("turn-1"),
      upsert(text("seg0:msg:1", "turn-1", "in_progress", "x")),
      eventFixture("event.turn_completed"),
    ])
    expect(t.turns).toHaveLength(1)
    expect(t.turns[0]).toMatchObject({
      turn_id: "turn-1",
      attempt: 2,
      stop_reason: "error",
    })
    expect(t.turns[0].failure?.class).toBe("usage_limit")
    expect(itemOf(t, "seg0:msg:1").status).toBe("completed")
  })

  it("event.request_withdrawn settles the request", () => {
    const t = run([
      open(approval("dialog-3", null, "Still there?")),
      eventFixture("event.request_withdrawn"),
    ])
    expect(t.openRequests).toEqual([])
  })

  it("every item fixture upserts as parsed, in order", () => {
    const names = [
      "item.user_message",
      "item.assistant_text",
      "item.reasoning",
      "item.plan",
      "item.todo",
      "item.tool_call",
      "item.subagent",
      "item.background_task",
      "item.delegation",
      "item.image_generation",
      "item.notice",
      "item.error",
      "item.segment_boundary",
      "item.unknown",
      "item.unknown_canonical",
      "item.unmodelled",
    ]
    const parsed = names.map((name) => {
      const item = parseItem(fixture(name))
      if (!item) throw new Error(name)
      return item
    })
    const t = run(parsed.map(upsert))
    expect(ids(t)).toEqual(parsed.map((item) => item.id))
    for (const item of parsed) expect(itemOf(t, item.id)).toEqual(item)
  })
})

const move = (
  id: string,
  method: MoveMethod,
  from: string,
  to: string
): Item => ({
  id,
  status: "completed",
  type: "segment_boundary",
  from_instance: from,
  to_instance: to,
  method,
  reason: "manual",
})

describe("accountLeftWith", () => {
  it("is the source a session was on when another one took over", () => {
    const t = transcriptFromSnapshot(
      {
        seq: 1,
        session: { instance: "codex@d" },
        items: [
          toolCall("c1"),
          move("m1", "transplant", "codex", "codex@b"),
          toolCall("c2"),
          move("m2", "fresh_with_handoff", "codex@b", "codex@c"),
          toolCall("c3"),
          move("m3", "fresh_with_history", "codex@c", "codex@b"),
          toolCall("c4"),
          move("m4", "resume_in_group", "codex@b", "codex@d"),
          toolCall("c5"),
        ],
      },
      null
    )
    // The first move took the session along, so it was left on `codex@b`.
    expect(accountLeftWith(sessionsOf(t), "c1")).toBe("codex@b")
    expect(accountLeftWith(sessionsOf(t), "c2")).toBe("codex@b")
    expect(accountLeftWith(sessionsOf(t), "c3")).toBe("codex@c")
    // In the session it runs now.
    expect(accountLeftWith(sessionsOf(t), "c4")).toBeNull()
    expect(accountLeftWith(sessionsOf(t), "c5")).toBeNull()
    expect(accountLeftWith(sessionsOf(t), "not loaded")).toBeNull()
  })
})

describe("currentGoalStep", () => {
  const goal = (id: string, name: string, parent: string | null = null) =>
    ({ ...toolCall(id, parent), name, canonical: "goal" }) as Item
  const stepOf = (items: Item[], connectionId = "conn-1") =>
    currentGoalStep({ ...empty(), items }, connectionId)

  it("is the latest of the session the agent is in", () => {
    const items = [
      goal("g1", "create_goal"),
      goal("g2", "update_goal"),
      goal("asked", "get_goal"),
      goal("child", "create_goal", "c1"),
      toolCall("c1"),
    ]
    expect(stepOf(items)).toBe("g2")
    // Another source of the same session: the goal is there still.
    const taken = move("m1", "resume_in_group", "codex", "codex@work")
    expect(stepOf([...items, taken])).toBe("g2")
  })

  it("is none while the transcript shown is another connection's", () => {
    const items = [goal("g1", "update_goal")]
    expect(stepOf(items, "conn-2")).toBeNull()
    // Read from the history.
    expect(currentGoalStep({ ...empty(null), items }, "conn-1")).toBeNull()
    expect(currentGoalStep(null, "conn-1")).toBeNull()
  })

  it("is none that an earlier session left behind", () => {
    const items = [
      goal("g1", "update_goal"),
      move("m1", "fresh_with_handoff", "open_code", "codex"),
      toolCall("c1"),
    ]
    expect(stepOf(items)).toBeNull()
    expect(stepOf([...items, goal("g2", "create_goal")])).toBe("g2")
    expect(stepOf([])).toBeNull()
  })
})

describe("agentOf", () => {
  const items = [
    toolCall("c1"),
    move("m1", "resume_in_group", "claude_code", "claude_code@work"),
    toolCall("c2"),
    move("m2", "fresh_with_handoff", "claude_code@work", "codex"),
    toolCall("c3"),
    move("m3", "resume_with_handoff", "codex", "claude_code@home"),
    toolCall("c4"),
  ]
  const transcript = (instance?: string) =>
    transcriptFromSnapshot({ seq: 1, session: { instance }, items }, null)

  it("is the one of the session an item is in", () => {
    const t = transcript("claude_code@home")
    expect(items.map((item) => agentOf(sessionsOf(t), item.id))).toEqual([
      "claude_code",
      "claude_code",
      "claude_code",
      // A boundary goes with what comes after it.
      "codex",
      "codex",
      "claude_code",
      "claude_code",
    ])
    // On its way: it goes to the session the conversation is in.
    expect(agentOf(sessionsOf(t), "not loaded")).toBe("claude_code")
  })

  it("is not known of a current session that names none", () => {
    const t = transcript()
    expect(agentOf(sessionsOf(t), "c4")).toBeNull()
    expect(agentOf(sessionsOf(t), "c3")).toBe("codex")
  })

  it("follows what is said later", () => {
    const t = transcriptFromSnapshot(
      { seq: 1, session: { instance: "claude_code" }, items: [toolCall("c1")] },
      "conn"
    )
    expect(agentOf(sessionsOf(t), "c1")).toBe("claude_code")
    expect(hadSeveralAgents(t.items)).toBe(false)
    const moved = {
      ...run(
        [upsert(move("m1", "fresh_with_handoff", "claude_code", "codex"))],
        t
      ),
      session: { instance: "codex" },
    }
    expect(agentOf(sessionsOf(moved), "c1")).toBe("claude_code")
    expect(agentOf(sessionsOf(moved), "m1")).toBe("codex")
    expect(hadSeveralAgents(moved.items)).toBe(true)
  })

  it("is one all along for a conversation that changes its source", () => {
    const { items } = run([
      upsert(move("m1", "fresh_with_handoff", "claude_code", "claude_code@b")),
    ])
    expect(hadSeveralAgents(items)).toBe(false)
  })
})

describe("sessionStartsOf", () => {
  const first = run([
    upsert(toolCall("c1")),
    upsert(move("m1", "fresh_with_handoff", "claude_code", "codex")),
    upsert(text("a1", "t2", "in_progress", "Do")),
  ])

  it("stays the same while none is added", () => {
    const starts = sessionStartsOf(first.items)
    expect(starts).toEqual([
      { at: 1, from: "claude_code", to: "codex", method: "fresh_with_handoff" },
    ])
    const later = run(
      [delta("a1", "text", 2, "ne."), upsert(toolCall("c2"))],
      first
    )
    expect(later.items).not.toBe(first.items)
    expect(sessionStartsOf(later.items)).toBe(starts)
  })

  it("has one that comes in, and none that is gone", () => {
    expect(sessionStartsOf(first.items)).toHaveLength(1)
    const moved = run(
      [upsert(move("m2", "resume_with_handoff", "codex", "claude_code"))],
      first
    )
    expect(sessionStartsOf(moved.items).map(({ at }) => at)).toEqual([1, 3])
    const cut = run([truncate("m2")], moved)
    expect(sessionStartsOf(cut.items).map(({ at }) => at)).toEqual([1])
  })
})

describe("lastOutOfReach", () => {
  const OLDER = { before: 4, prefix_hash: "0" }
  /** A message as the agent's own history has it, the handoff before it. */
  const told = (id: string): Item => ({
    id,
    status: "completed",
    type: "user_message",
    source: "prompt",
    content: [
      {
        type: "text",
        text: "This conversation continues from an earlier session (with another agent: Codex). This is a record.\n[end of the earlier conversation]\n\nGo on",
      },
    ],
  })
  const back = move("s2:move:2", "resume_with_handoff", "codex", "claude_code")
  const reach = (items: Item[], older: typeof OLDER | null = null) =>
    items[lastOutOfReach({ items, older })]?.id ?? null

  it("is nothing in a conversation of one session", () => {
    const items = [user("s0:u1", "t1", "op-1"), user("s0:u2", "t2", "op-2")]
    expect(reach(items)).toBeNull()
    expect(reach(items, OLDER)).toBeNull()
  })

  it("is the message with the handoff in the agent's history", () => {
    const items = [
      user("s1:u1", "t1"),
      back,
      user("s2:u2", "t2"),
      told("s2:u3"),
      user("s2:u4", "t4"),
      user("s2:u5", "t5", "op-5"),
    ]
    // `s2:u2` was typed in a terminal while Codex had the conversation.
    expect(reach(items)).toBe("s2:u3")
    // The switch is before what is loaded, then the message is, too.
    expect(reach(items.slice(2), OLDER)).toBe("s2:u3")
    expect(reach(items.slice(4), OLDER)).toBeNull()
  })

  it("is the first message sent from here while it is live", () => {
    const items = [
      user("s1:u1", "t1", "op-1"),
      back,
      user("s2:u2", "t2"),
      user("s2:u3", "t3", "op-3"),
      user("s2:u4", "t4", "op-4"),
    ]
    expect(reach(items)).toBe("s2:u3")
    expect(reach(items.slice(3), OLDER)).toBe("s2:u3")
  })

  it("is all there is until that message comes", () => {
    const items = [user("s1:u1", "t1", "op-1"), back, user("s2:u2", "t2")]
    expect(reach(items)).toBe("s2:u2")
  })

  it.each(["fresh_with_history", "fresh_with_handoff"] as const)(
    "is the first message of a new session, told or not (%s)",
    (method) => {
      const items = [
        user("s0:u1", "t1", "op-1"),
        move("s2:move:2", method, "claude_code", "codex"),
      ]
      expect(reach(items)).toBe("s2:move:2")
      // Read back, with nothing on it that says so; then one more is sent.
      items.push(user("s2:u2", "t2"), user("s2:u3", "t3"))
      expect(reach(items)).toBe("s2:u2")
      items.push(user("s2:u4", "t4", "op-4"))
      expect(reach(items)).toBe("s2:u2")
    }
  )
})
