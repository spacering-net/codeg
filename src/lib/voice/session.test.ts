import { describe, expect, it } from "vitest"

import {
  canStart,
  discardAction,
  IDLE_SESSION,
  maySend,
  reduceSession,
  type SessionEvent,
  type SessionState,
} from "./session"

const run = (events: SessionEvent[], from: SessionState = IDLE_SESSION) =>
  events.reduce(reduceSession, from)

const recording: SessionEvent[] = [
  { type: "start", id: 1 },
  { type: "recording", id: 1, at: 5 },
]
const partial = { stable: "one", tail: "two" }

describe("reduceSession", () => {
  it("goes from the press to the text", () => {
    let state = run([{ type: "start", id: 1 }])
    expect(state.phase).toBe("starting")
    state = run([{ type: "recording", id: 1, at: 5 }], state)
    expect(state).toMatchObject({ phase: "recording", startedAt: 5 })
    state = run([{ type: "finish", id: 1 }], state)
    expect(state.phase).toBe("transcribing")
    state = run([{ type: "polish", id: 1 }], state)
    expect(state.phase).toBe("polishing")
    expect(run([{ type: "end", id: 1 }], state)).toBe(IDLE_SESSION)
  })

  it("ignores what an earlier attempt still brings", () => {
    const state = run([
      ...recording,
      { type: "end", id: 1 },
      { type: "start", id: 2 },
    ])
    const late: SessionEvent[] = [
      { type: "recording", id: 1, at: 9 },
      { type: "partial", id: 1, partial },
      { type: "finish", id: 1 },
      { type: "fail", id: 1, problem: "internal", canRetry: true },
      { type: "end", id: 1 },
    ]
    for (const event of late) expect(reduceSession(state, event)).toBe(state)
  })

  it("ends a recording that was stopped while the microphone opened", () => {
    const state = run([
      { type: "start", id: 1 },
      { type: "finish", id: 1 },
    ])
    expect(state).toMatchObject({ phase: "starting", finishWanted: true })
    expect(run([{ type: "recording", id: 1, at: 5 }], state).phase).toBe(
      "transcribing"
    )
  })

  it("shows partial text only while recording", () => {
    const state = run([...recording, { type: "partial", id: 1, partial }])
    expect(state.partial).toBe(partial)
    const after = run([{ type: "finish", id: 1 }], state)
    expect(after.partial).toBeNull()
    expect(run([{ type: "partial", id: 1, partial }], after)).toBe(after)
  })

  it("goes on without a send that was taken back", () => {
    const state = run([
      ...recording,
      { type: "send", id: 1 },
      { type: "finish", id: 1 },
      { type: "unsend", id: 1 },
    ])
    expect(state).toMatchObject({ phase: "transcribing", sendPending: false })
  })

  it("lets go of a waiting send when it fails, and retries as a new one", () => {
    const failed = run([
      ...recording,
      { type: "send", id: 1 },
      { type: "fail", id: 1, problem: "network", canRetry: true },
    ])
    expect(failed).toMatchObject({
      phase: "error",
      problem: "network",
      sendPending: false,
    })
    expect(canStart(failed)).toBe(false)
    expect(run([{ type: "start", id: 2 }], failed)).toBe(failed)
    const again = run([{ type: "retry", id: 1, next: 2 }], failed)
    expect(again).toMatchObject({ id: 2, phase: "transcribing", problem: null })
  })

  it("starts over an error that holds no audio", () => {
    const failed = run([
      { type: "start", id: 1 },
      { type: "fail", id: 1, problem: "mic_denied", canRetry: false },
    ])
    expect(run([{ type: "retry", id: 1, next: 2 }], failed)).toBe(failed)
    expect(run([{ type: "start", id: 2 }], failed).phase).toBe("starting")
  })
})

it("discards by phase", () => {
  expect(discardAction("idle")).toBe("nothing")
  expect(discardAction("polishing")).toBe("skipPolish")
  for (const phase of [
    "starting",
    "recording",
    "transcribing",
    "error",
  ] as const) {
    expect(discardAction(phase)).toBe("throwAway")
  }
})

describe("maySend", () => {
  const good = { text: "hi", incomplete: false, inserted: true, left: false }

  it("sends what came out whole, in front of the person", () => {
    expect(maySend(good)).toBe(true)
  })

  it.each([
    ["empty", { text: " \n" }],
    ["incomplete", { incomplete: true }],
    ["not inserted", { inserted: false }],
    ["away", { left: true }],
  ])("does not send when %s", (_, change) => {
    expect(maySend({ ...good, ...change })).toBe(false)
  })
})
