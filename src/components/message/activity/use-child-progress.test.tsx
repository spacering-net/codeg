import { act, renderHook } from "@testing-library/react"
import { afterEach, describe, expect, it } from "vitest"

import type { Item, ItemStatus, TurnSummary } from "@/lib/agent-contract"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime/store"
import { transcriptFromSnapshot } from "@/stores/conversation-runtime/transcript"
import { useChildProgress, useChildWords } from "./use-child-progress"

const CHILD_CONVERSATION = 41

function call(id: string, status: ItemStatus, title: string): Item {
  return {
    id,
    turn_id: "t1",
    type: "tool_call",
    status,
    name: "Bash",
    canonical: "shell",
    title,
  }
}

function text(id: string, value: string): Item {
  return {
    id,
    turn_id: "t1",
    type: "assistant_text",
    status: "in_progress",
    text: value,
  }
}

/** Show the child connection's transcript in its conversation, its turn
 *  running unless `ended`. */
function show(items: Item[], ended = false) {
  const turn: TurnSummary = ended
    ? { turn_id: "t1", attempt: 1, stop_reason: "end_turn" }
    : { turn_id: "t1", attempt: 1 }
  const transcript = transcriptFromSnapshot(
    { seq: 1, turns: [turn], items, session: {} },
    "child"
  )
  useConversationRuntimeStore
    .getState()
    .actions.setTranscript(CHILD_CONVERSATION, transcript)
}

afterEach(() => {
  resetConversationRuntimeStore()
})

describe("useChildProgress", () => {
  it("follows the child's tool calls and ignores everything else", () => {
    show([])
    const { result } = renderHook(() => useChildProgress("child"))
    expect(result.current).toBeNull()

    act(() => show([call("a", "in_progress", "pnpm test")]))
    const running = result.current
    expect(running).toEqual({ steps: 0, marks: [], lastStep: "pnpm test" })

    // Streamed text changes the transcript, not the tally: same object back.
    act(() => show([call("a", "in_progress", "pnpm test"), text("x", "…")]))
    expect(result.current).toBe(running)

    act(() => show([call("a", "failed", "pnpm test")]))
    expect(result.current).toEqual({
      steps: 1,
      marks: ["failed"],
      lastStep: "pnpm test",
    })
  })

  it("has nothing once the child's turn ended", () => {
    show([call("a", "completed", "pnpm test")], true)
    const { result } = renderHook(() => useChildProgress("child"))
    expect(result.current).toBeNull()
  })

  it("has nothing to say without a connection, or one no view shows", () => {
    show([call("a", "in_progress", "pnpm test")])
    expect(renderHook(() => useChildProgress(null)).result.current).toBeNull()
    expect(
      renderHook(() => useChildProgress("other")).result.current
    ).toBeNull()
  })
})

describe("useChildWords", () => {
  it("is what a running child said last, and empty while it only thinks", () => {
    const { result } = renderHook(() => useChildWords("child"))
    expect(result.current).toBeNull()

    act(() => show([]))
    expect(result.current).toBe("")

    act(() => show([text("x", "Looking at it."), text("y", "")]))
    expect(result.current).toBe("Looking at it.")

    act(() => show([text("x", "Looking at it.")], true))
    expect(result.current).toBeNull()
  })
})
