import { describe, expect, it } from "vitest"
import type { Item } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"
import { replyItem, userItem } from "./__fixtures__/runtime-session"
import { rowOfItem, type JumpRow } from "./conversation-jumper"

const turnView = (turnId: string, ...items: Item[]): TimelineTurnView => ({
  key: turnId,
  turn: { turn_id: turnId, attempt: 1, stop_reason: "end_turn" },
  items,
  live: false,
})
const row = (key: string, itemId?: string): JumpRow =>
  itemId === undefined ? { key } : { key, group: { id: itemId } }

// The owner's `u2` came in while the first reply was being given, which went
// on in a turn of its own.
const TIMELINE = [
  turnView(
    "t1",
    userItem("u1", "t1", "Question"),
    replyItem("a1", "t1", "First", "completed"),
    replyItem("a2", "t1", "Second", "completed"),
    userItem("u2", "t1", "One more thing"),
    replyItem("a3", "t1", "Third", "completed")
  ),
  turnView("t2", replyItem("a4", "t2", "Fourth", "completed")),
  turnView("t3", userItem("u3", "t3", "Next")),
]
const ROWS = [
  row("user-u1", "u1"),
  row("assistant-a1", "a1"),
  row("user-u2", "u2"),
  row("assistant-a3", "a3"),
  row("divider"),
  row("user-u3", "u3"),
  row("pending-typing"),
]

describe("rowOfItem", () => {
  it("finds the row an item names", () => {
    expect(rowOfItem(TIMELINE, ROWS, "u1")).toEqual({
      index: 0,
      key: "user-u1",
    })
    expect(rowOfItem(TIMELINE, ROWS, "u3")).toEqual({
      index: 5,
      key: "user-u3",
    })
  })

  it("finds the reply an item is in the middle of", () => {
    expect(rowOfItem(TIMELINE, ROWS, "a2")?.key).toBe("assistant-a1")
  })

  it("finds the reply that takes in the turn of an item", () => {
    expect(rowOfItem(TIMELINE, ROWS, "a4")?.key).toBe("assistant-a3")
  })

  it("finds a message sent in the middle of a turn", () => {
    expect(rowOfItem(TIMELINE, ROWS, "u2")?.key).toBe("user-u2")
  })

  it("finds nothing for an item that isn't there", () => {
    expect(rowOfItem(TIMELINE, ROWS, "a9")).toBeNull()
  })

  it("finds nothing for an item that was taken back", () => {
    const timeline = [
      turnView(
        "t1",
        userItem("u1", "t1", "Question"),
        replyItem("a1", "t1", "First", "retracted")
      ),
    ]
    expect(rowOfItem(timeline, ROWS, "a1")).toBeNull()
  })
})
