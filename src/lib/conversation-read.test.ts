import { describe, expect, it } from "vitest"

import { isUnread, withLaterReadState } from "./conversation-read"

describe("isUnread", () => {
  // Shared with `is_unread_matches_the_shared_table` in
  // crates/codeg-core/src/models/conversation.rs: the same cases, the same
  // answers.
  const cases: [number | null, number | null, boolean][] = [
    [null, null, false],
    [null, 5, false],
    [5, null, true],
    [5, 4, true],
    [5, 5, false],
    [5, 6, false],
  ]
  it.each(cases)("turn %s, read %s → %s", (turn, read, unread) => {
    expect(isUnread({ turn_ended_at: turn, read_through_at: read })).toBe(
      unread
    )
  })

  it("reads a row without the fields as read", () => {
    expect(isUnread({})).toBe(false)
  })
})

describe("withLaterReadState", () => {
  it("keeps the incoming row when it is as new", () => {
    const next = { id: 1, turn_ended_at: 9, read_through_at: 9 }
    expect(
      withLaterReadState({ turn_ended_at: 5, read_through_at: 5 }, next)
    ).toBe(next)
  })

  it("never moves either field back", () => {
    expect(
      withLaterReadState(
        { turn_ended_at: 9, read_through_at: 9 },
        { id: 1, turn_ended_at: 5, read_through_at: null }
      )
    ).toEqual({ id: 1, turn_ended_at: 9, read_through_at: 9 })
  })
})
